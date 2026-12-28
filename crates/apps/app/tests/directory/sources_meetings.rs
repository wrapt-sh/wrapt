//! The creation source of Meetings (ADR-0126 section 6): the external guests of a meeting, from
//! the match job to the Directory, with the CRM on and off. Needs `WRAPT_TEST_DATABASE_URL`.
//! Fictional data only.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{EraseMode, SetMatchOverride, SubjectIdentifiers};
use wrapt_jobs::JobDraft;
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

use crate::support::sources::{
    Admin, after_the_list, counts, crm_creates, held, hold, isolate, made, made_of, serve,
    sources_of, told,
};
use crate::support::{MAYA, TestApp, app_with, load_fixture_people, sync_jobs};

const GUESTS: &str = "meetings.guests";

struct W {
    t: TestApp,
    admin: Admin,
    cx: Ctx,
}

/// A meeting as the calendar import leaves it, `standard` and external.
struct Meeting {
    number: i64,
    start: Timestamp,
    privacy: &'static str,
    category: &'static str,
    status: &'static str,
    decision: &'static str,
    project: Uuid,
}

async fn world() -> W {
    let t = app_with(Vec::new()).await;
    sync_jobs(&t).await;
    load_fixture_people(&t).await;
    let cx = Ctx::system("sources.tests", t.app.platform.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    serve(&t).await;
    let admin = Admin::new(&t).await;
    let w = W { t, admin, cx };
    let body = json!({"name": "Lumen Works", "domains": ["lumen.example"]});
    let (status, made) = w
        .admin
        .call("POST", "/api/v1/companies", Some(body), None)
        .await;
    assert_eq!(status, 201, "{made}");
    w
}

impl W {
    /// `minutes` from now.
    fn at(&self, minutes: i64) -> Timestamp {
        let now = self.t.clock.now().as_jiff();
        Timestamp::from_jiff(now + jiff::SignedDuration::from_mins(minutes))
    }

    fn meeting(&self, number: i64) -> Meeting {
        Meeting {
            number,
            start: self.at(60),
            privacy: "standard",
            category: "unknown",
            status: "awaiting_notes",
            decision: "import",
            project: DEFAULT_PROJECT_ID,
        }
    }

    /// Stores `m` with `guests` and matches it, as the import does.
    async fn matched(&self, m: Meeting, guests: &[&str]) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO meetings.meeting (id, number, created_by, updated_by, created_via, \
               updated_via, title, created_from, project_id, owner_user_id, kind, category, \
               status, record_decision, privacy, scheduled_start, scheduled_end, crm_input_gen) \
             VALUES ($1, $2, $3, $3, '{}', '{}', 'Fictional call', 'calendar', $4, $3, 'external', \
                     $5, $6, $7, $8, $9, $9::timestamptz + interval '30 minutes', 1)",
        )
        .bind(id)
        .bind(m.number)
        .bind(MAYA.as_uuid())
        .bind(m.project)
        .bind(m.category)
        .bind(m.status)
        .bind(m.decision)
        .bind(m.privacy)
        .bind(m.start)
        .execute(self.t.test.admin())
        .await
        .unwrap();
        for email in guests {
            sqlx::query(
                "INSERT INTO meetings.participant (id, meeting_id, display_name, email) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(id)
            .bind(format!("Guest {}", email.split('@').next().unwrap()))
            .bind(email)
            .execute(self.t.test.admin())
            .await
            .unwrap();
        }
        self.matches(id).await;
        id
    }

    async fn matches(&self, meeting: Uuid) {
        let p = &self.t.app.platform;
        let mut tx = wrapt_db::Tx::begin(self.t.test.db(), wrapt_meetings::SCHEMA, &self.cx)
            .await
            .unwrap();
        let args = json!({"meeting_id": meeting});
        let jobs = p.late_jobs.get().unwrap();
        jobs.enqueue(
            &mut tx,
            JobDraft::new(wrapt_meetings::CRM_MATCH_KIND, &args),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        self.settle().await;
    }

    /// The meetings happened, with notes, longer ago than Meetings keeps them.
    async fn long_ago(&self, meetings: &[Uuid]) {
        for meeting in meetings {
            for sql in [
                "UPDATE meetings.meeting SET status = 'imported', \
                   scheduled_start = scheduled_start - interval '40 months', \
                   scheduled_end = scheduled_end - interval '40 months' WHERE id = $1",
                "INSERT INTO meetings.capture (id, meeting_id, provider, provider_ref, \
                   owner_user_id, status, summary_md) \
                 SELECT gen_random_uuid(), id, 'granola', 'not_' || number, owner_user_id, \
                   'imported', 'Fictional notes.' FROM meetings.meeting WHERE id = $1",
            ] {
                sqlx::query(sql)
                    .bind(meeting)
                    .execute(self.t.test.admin())
                    .await
                    .unwrap();
            }
        }
    }

    /// The daily retention run.
    async fn sweep(&self) {
        self.t.app.platform.privacy.plan_sweep().await.unwrap();
        self.settle().await;
        let failed: Vec<String> =
            sqlx::query_scalar("SELECT module FROM privacy.sweep WHERE status <> 'done'")
                .fetch_all(self.t.test.admin())
                .await
                .unwrap();
        assert!(failed.is_empty(), "{failed:?}");
    }

    async fn settle(&self) {
        let report = drain_until_idle(&self.t.app.jobs, self.t.test.db(), DrainOptions::new())
            .await
            .unwrap();
        assert_eq!((report.discarded, report.retried), (0, 0), "{report:?}");
    }

    async fn crm(&self, on: bool) {
        let state = if on { "enabled" } else { "disabled" };
        sqlx::query("UPDATE plugins.plugin SET state = $1 WHERE id = 'crm'")
            .bind(state)
            .execute(self.t.test.admin())
            .await
            .unwrap();
        let p = &self.t.app.platform;
        p.plugin_gate.refresh(&p.plugins).await.unwrap();
    }

    async fn erased(&self, email: &str) {
        let body = json!({"full_name": "Eve Example", "emails": [{"email": email}]});
        wrapt_app::modules::crm::service(&self.t.app.platform)
            .create_person(&self.cx, serde_json::from_value(body).unwrap())
            .await
            .unwrap();
        let subject = SubjectIdentifiers {
            emails: vec![email.to_owned()],
            person_refs: Vec::new(),
        };
        wrapt_app::modules::crm::privacy(&self.t.app.platform)
            .erase(&self.cx, &subject, EraseMode::Delete)
            .await
            .unwrap();
    }

    /// The person a guest is linked to in the meeting.
    async fn link_of(&self, meeting: Uuid, email: &str) -> Option<String> {
        sqlx::query_scalar(
            "SELECT person_ref FROM meetings.participant WHERE meeting_id = $1 AND email = $2",
        )
        .bind(meeting)
        .bind(email)
        .fetch_one(self.t.test.admin())
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn every_guest_becomes_a_person_only_while_the_source_is_on() {
    let w = world().await;
    w.erased("eve@erased.example").await;
    let nobody: SetMatchOverride = serde_json::from_value(
        json!({"subject_kind": "meeting", "subject_key": "M-9009", "target": null}),
    )
    .unwrap();
    wrapt_app::modules::crm::service(&w.t.app.platform)
        .set_override(&w.cx, nobody)
        .await
        .unwrap();
    let before = held(&w.t).await;
    w.matched(
        w.meeting(9001),
        &["ann@lumen.example", "sam@stranger.example"],
    )
    .await;
    let by_rule = held(&w.t).await;
    assert_eq!(by_rule.0, before.0 + 1, "off: only the known organization");
    assert!(made(&w.t).await.is_empty());

    w.t.clock.advance(jiff::SignedDuration::from_mins(5));
    w.admin.switch(GUESTS, true).await;
    let held_before = Meeting {
        start: w.at(-120),
        ..w.meeting(9002)
    };
    w.matched(held_before, &["pat@past.example"]).await;
    let private = Meeting {
        privacy: "private",
        ..w.meeting(9003)
    };
    w.matched(private, &["pip@private.example"]).await;
    let recruiting = Meeting {
        category: "candidate",
        ..w.meeting(9004)
    };
    w.matched(recruiting, &["rec@candidate.example"]).await;
    let cancelled = Meeting {
        status: "cancelled",
        ..w.meeting(9005)
    };
    w.matched(cancelled, &["cal@cancelled.example"]).await;
    let skipped = Meeting {
        decision: "skip",
        ..w.meeting(9006)
    };
    w.matched(skipped, &["sky@skipped.example"]).await;
    w.matched(w.meeting(9009), &["ola@override.example"]).await;
    assert_eq!(held(&w.t).await, by_rule, "none of these gives a guest");

    let call = w
        .matched(
            w.meeting(9010),
            &[
                "sam@stranger.example",
                "gil@gmail.com",
                "bea@lumen.example",
                "dex@mailinator.com",
                "oli@wrapt.example",
                "eve@erased.example",
            ],
        )
        .await;
    let people = made(&w.t).await;
    let shown: Vec<(&str, &str)> = people
        .iter()
        .map(|m| (m.value.as_str(), m.name.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("gil@gmail.com", "Guest gil"),
            ("sam@stranger.example", "Guest sam")
        ]
    );
    for person in &people {
        assert_eq!(person.creation_source, GUESTS);
        assert_eq!(person.sources, ["meetings"]);
        assert_eq!(person.data_class.as_deref(), Some("crm.pii"));
        assert_eq!(
            person.evidence,
            json!({"meeting": "M-9010", "creation_source": GUESTS})
        );
    }
    assert_eq!(held(&w.t).await.0, by_rule.0 + 3, "and Bea by the rule");
    // The meeting shows who the CRM knows, as before.
    assert!(w.link_of(call, "bea@lumen.example").await.is_some());
    assert_eq!(w.link_of(call, "sam@stranger.example").await, None);
    w.matches(call).await;
    assert_eq!(made(&w.t).await, people, "matched again: nobody twice");

    w.crm(false).await;
    w.matched(w.meeting(9011), &["ida@island.example"]).await;
    assert_eq!(
        made_of(&w.t).await,
        [
            "gil@gmail.com",
            "ida@island.example",
            "sam@stranger.example"
        ],
        "the CRM is not needed"
    );
    w.crm(true).await;

    w.admin.switch(GUESTS, false).await;
    let there = held(&w.t).await;
    w.matched(w.meeting(9012), &["zoe@later.example"]).await;
    assert_eq!(held(&w.t).await, there, "off: nobody new, nobody goes");
}

/// With projects kept apart, a guest belongs to the project of the meeting.
#[tokio::test]
async fn a_guest_belongs_to_the_project_of_the_meeting() {
    let w = world().await;
    let other = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'second', 'Second')")
        .bind(other)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let project_of = async |email: &str| -> Uuid {
        sqlx::query_scalar(
            "SELECT p.project_id FROM directory.person p JOIN directory.identifier i \
             ON i.entity_id = p.id WHERE i.value_norm = $1 AND i.valid_to IS NULL",
        )
        .bind(email)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
    };
    w.admin.switch(GUESTS, true).await;
    let meeting = |number| Meeting {
        project: other,
        ..w.meeting(number)
    };
    w.matched(meeting(9001), &["sam@stranger.example"]).await;
    assert_eq!(project_of("sam@stranger.example").await, DEFAULT_PROJECT_ID);
    isolate(&w.t).await;
    w.matched(meeting(9002), &["ida@island.example"]).await;
    assert_eq!(project_of("ida@island.example").await, other);
}

/// The guests of earlier meetings come only with a back-fill: a guest of two meetings once, and
/// none of a meeting past the retention or of one the source never takes.
#[tokio::test]
async fn earlier_guests_are_added_by_a_back_fill() {
    let w = world().await;
    w.erased("eve@erased.example").await;
    let nobody: SetMatchOverride = serde_json::from_value(
        json!({"subject_kind": "meeting", "subject_key": "M-9009", "target": null}),
    )
    .unwrap();
    wrapt_app::modules::crm::service(&w.t.app.platform)
        .set_override(&w.cx, nobody)
        .await
        .unwrap();
    let guests = [
        "ann@lumen.example",
        "sam@stranger.example",
        "eve@erased.example",
        "dex@mailinator.com",
    ];
    w.matched(w.meeting(9001), &guests).await;
    w.matched(w.meeting(9002), &["sam@stranger.example"]).await;
    let ancient = Meeting {
        start: w.at(-60 * 24 * 31 * 37),
        ..w.meeting(9003)
    };
    w.matched(ancient, &["ancient@past.example"]).await;
    let private = Meeting {
        privacy: "private",
        ..w.meeting(9004)
    };
    w.matched(private, &["pip@private.example"]).await;
    let recruiting = Meeting {
        category: "candidate",
        ..w.meeting(9005)
    };
    w.matched(recruiting, &["rec@candidate.example"]).await;
    w.matched(w.meeting(9009), &["ola@override.example"]).await;
    let before = held(&w.t).await;

    w.t.clock.advance(jiff::SignedDuration::from_mins(5));
    w.admin.switch(GUESTS, true).await;
    let preview = w.admin.preview(GUESTS).await;
    // Sam; Eve; Ann, and Sam again; the disposable address; the ancient meeting.
    assert_eq!(counts(&preview), [1, 1, 2, 1, 1], "{preview}");
    assert_eq!(held(&w.t).await, before);
    let run = w.admin.start(GUESTS, &preview).await;
    w.settle().await;
    let run: Value = w.admin.run(&run).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert_eq!(counts(&run), [1, 1, 2, 1]);
    let people = made(&w.t).await;
    assert_eq!(people.len(), 1);
    assert_eq!(people[0].value, "sam@stranger.example");
    assert_eq!(
        people[0].evidence,
        json!({"meeting": "M-9002", "creation_source": GUESTS})
    );
    assert_eq!(held(&w.t).await.0, before.0 + 1);
}

/// A meeting that became private, was deleted or lost a guest after the back-fill read its list
/// gives nobody.
#[tokio::test]
async fn a_guest_is_not_added_by_a_back_fill_once_the_meeting_is_closed_to_it() {
    let w = world().await;
    let mut meetings = Vec::new();
    for (key, guest) in [
        (9001, "ann@stranger.example"),
        (9002, "pip@stranger.example"),
        (9003, "del@stranger.example"),
        (9004, "gus@stranger.example"),
    ] {
        meetings.push(w.matched(w.meeting(key), &[guest]).await);
    }
    w.t.clock.advance(jiff::SignedDuration::from_mins(5));
    w.admin.switch(GUESTS, true).await;
    let preview = w.admin.preview(GUESTS).await;
    assert_eq!(counts(&preview), [4, 0, 0, 0, 0], "{preview}");
    let run = w.admin.start(GUESTS, &preview).await;
    after_the_list(&w.t, w.settle(), async {
        for (sql, meeting) in [
            (
                "UPDATE meetings.meeting SET privacy = 'private' WHERE id = $1",
                1,
            ),
            (
                "UPDATE meetings.meeting SET deleted_at = now() WHERE id = $1",
                2,
            ),
            (
                "DELETE FROM meetings.participant WHERE meeting_id = $1 AND NOT internal",
                3,
            ),
        ] {
            let done = sqlx::query(sql)
                .bind(meetings[meeting])
                .execute(w.t.test.admin())
                .await
                .unwrap();
            assert_eq!(done.rows_affected(), 1, "{sql}");
        }
    })
    .await;
    let run: Value = w.admin.run(&run).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert_eq!(counts(&run), [1, 0, 0, 3]);
    assert_eq!(made_of(&w.t).await, ["ann@stranger.example"]);
}

/// What the source wrote about a guest ends when no meeting it would take keeps the address: the
/// notes are past the retention, the meeting is not to be imported, was deleted or became
/// private. Another meeting or a legal hold keeps it, and so does what another plugin says. The
/// record stays.
#[tokio::test]
async fn what_a_meeting_told_ends_when_no_meeting_keeps_the_guest() {
    let w = world().await;
    w.admin.switch(GUESTS, true).await;
    let mut meetings = Vec::new();
    for (key, guest) in [
        (9001, "ann@stranger.example"),
        (9002, "pip@stranger.example"),
        (9003, "del@stranger.example"),
        (9004, "pru@stranger.example"),
        (9005, "eva@stranger.example"),
        (9006, "eva@stranger.example"),
        (9007, "hal@stranger.example"),
        (9008, "tia@stranger.example"),
        (9009, "ivo@stranger.example"),
        (9010, "sam@stranger.example"),
        // The Directory keeps the host in ASCII.
        (9011, "uli@bücher.example"),
    ] {
        meetings.push(w.matched(w.meeting(key), &[guest]).await);
    }
    assert_eq!(made_of(&w.t).await.len(), 10);
    // The CRM makes Tia its own, and Meetings meets her there once more.
    crm_creates(&w.t, "Tia Example", "tia@stranger.example").await;
    w.matches(meetings[7]).await;
    let both = ["crm", "meetings", "row of the CRM"];
    assert_eq!(told(&w.t, "tia@stranger.example").await, both);
    // The purge and a hold know a meeting by its entity.
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         SELECT id, 'M', number, 'meetings', 'meeting', title, 'org' FROM meetings.meeting",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    hold(&w.admin, "M-9007").await;
    let ivo: i64 =
        sqlx::query_scalar("SELECT number FROM directory.person WHERE display_name = 'Guest ivo'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    hold(&w.admin, &format!("P-{ivo}")).await;

    w.sweep().await;
    assert_eq!(made_of(&w.t).await.len(), 9, "every meeting is still there");

    w.long_ago(&[
        meetings[0],
        meetings[4],
        meetings[6],
        meetings[7],
        meetings[8],
    ])
    .await;
    for (sql, meeting) in [
        (
            "UPDATE meetings.meeting SET record_decision = 'skip' WHERE id = $1",
            1,
        ),
        (
            "UPDATE meetings.meeting SET deleted_at = now() WHERE id = $1",
            2,
        ),
        (
            "UPDATE meetings.meeting SET record_decision = 'import_private' WHERE id = $1",
            3,
        ),
    ] {
        sqlx::query(sql)
            .bind(meetings[meeting])
            .execute(w.t.test.admin())
            .await
            .unwrap();
    }
    let before = held(&w.t).await;
    // The retention runs whatever the state of the plugin is.
    sqlx::query("UPDATE plugins.plugin SET state = 'disabled' WHERE id = 'meetings'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.sweep().await;
    assert_eq!(
        made_of(&w.t).await,
        [
            "eva@stranger.example",
            "hal@stranger.example",
            "ivo@stranger.example",
            "sam@stranger.example",
            "uli@xn--bcher-kva.example"
        ],
        "another meeting, a held meeting, a held person, two recent meetings"
    );
    for gone in ["ann", "pip", "del", "pru"] {
        assert!(
            told(&w.t, &format!("{gone}@stranger.example"))
                .await
                .is_empty(),
            "{gone}"
        );
        assert!(sources_of(&w.t, &format!("Guest {gone}")).await.is_empty());
    }
    assert_eq!(held(&w.t).await, before, "no record is deleted");
    assert_eq!(
        told(&w.t, "tia@stranger.example").await,
        ["crm", "row of the CRM"]
    );
    assert_eq!(sources_of(&w.t, "Tia Example").await, ["crm"]);
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM directory.identifier_assertion WHERE evidence ->> 'meeting' \
           NOT IN ('M-9005', 'M-9006', 'M-9007', 'M-9009', 'M-9010', 'M-9011')",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(left, 0, "nor what it was based on");
    // The Directory and the CRM still hold the same.
    serve(&w.t).await;
}
