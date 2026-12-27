//! Auto-create per series (CC3 G5, plan D12; MTG-FR-47): items go to Tasks with `mode: Create`
//! only for an internal, standard meeting of a series whose organiser switched it on, for a
//! clear owner at 0.9 or more. Everything else stays a suggestion.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_tasks_api::Mode;

use super::support::ai::growth_insights;
use super::support::google::Cal;
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const TEAM: [(&str, &str); 3] = [
    ("ada@wrapt.example", "accepted"),
    ("ben@wrapt.example", "accepted"),
    ("cleo@wrapt.example", "accepted"),
];

fn instance(attendees: &[(&'static str, &'static str)]) -> Cal {
    Cal::new("evt-m_1", "2026-10-20T10:00:00Z", "2026-10-20T10:30:00Z")
        .ical("uid-m")
        .instance_of("evt-m", "2026-10-20T10:00:00Z")
        .titled("Weekly growth")
        .with_attendees(attendees.to_vec())
}

/// The weekly series with one 20 October occurrence; auto-create is switched on.
async fn series(f: &Fx, attendees: &[(&'static str, &'static str)]) {
    f.google
        .set_instances("evt-m", vec![instance(attendees).event()]);
    f.cal(
        &Cal::new("evt-m", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
            .ical("uid-m")
            .master()
            .titled("Weekly growth"),
    )
    .await;
    f.drain_jobs().await;
    sqlx::query("UPDATE meetings.series SET auto_create_tasks = true")
        .execute(f.test.admin())
        .await
        .unwrap();
}

fn owned(text: &str, who: &str, basis: &str, confidence: Option<f64>, evidence: &str) -> Value {
    let mut owner = json!({"participant": who, "basis": basis});
    if let Some(c) = confidence {
        owner["confidence"] = json!(c);
    }
    json!({
        "text": text, "owner": owner, "due": null, "evidence": [evidence],
        "kind_hint": null, "refs": [], "owner_side": "internal"
    })
}

#[tokio::test]
async fn auto_create_sends_mode_create_for_confident_internal_items() {
    let f = Fx::new().await;
    series(&f, &TEAM).await;
    let mut out = growth_insights();
    out["action_items"] = json!([
        owned(
            "Ship the pricing page",
            "p2",
            "self_commitment",
            Some(0.95),
            "s0002"
        ),
        owned(
            "Update the launch checklist",
            "p3",
            "assigned_by_name",
            Some(0.9),
            "s0003"
        ),
        owned(
            "Call the vendor",
            "p2",
            "role_inferred",
            Some(0.99),
            "s0003"
        ),
        owned(
            "Tidy the backlog",
            "p3",
            "self_commitment",
            Some(0.89),
            "s0004"
        ),
        owned(
            "Write release notes",
            "p2",
            "self_commitment",
            None,
            "s0002"
        )
    ]);
    let meeting = f
        .process(&NoteSpec::growth("not_aaa", "evt-m_1"), out)
        .await;
    assert_eq!(f.tasks.create_count(), 5);
    for title in ["Ship the pricing page", "Update the launch checklist"] {
        let c = f.tasks.created_titled(title);
        assert_eq!(c.mode, Some(Mode::Create), "{title}");
    }
    assert_eq!(
        f.tasks.created_titled("Ship the pricing page").assignee_id,
        Some(UserId::from_uuid(user(2).as_uuid()))
    );
    for title in ["Call the vendor", "Tidy the backlog", "Write release notes"] {
        let c = f.tasks.created_titled(title);
        assert_eq!(c.mode, Some(Mode::Suggest), "{title}");
    }
    // A created task is an accepted item, with its task; a suggestion waits for a person.
    let states: Vec<(String, String, bool)> = sqlx::query(
        "SELECT text, state, task_ref IS NOT NULL AS linked FROM meetings.action_item \
         WHERE meeting_id = $1 ORDER BY text",
    )
    .bind(meeting)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("text"), r.get("state"), r.get("linked")))
    .collect();
    let state_of = |t: &str| states.iter().find(|s| s.0 == t).unwrap().1.clone();
    assert_eq!(state_of("Ship the pricing page"), "accepted");
    assert_eq!(state_of("Update the launch checklist"), "accepted");
    assert_eq!(state_of("Call the vendor"), "suggested");
    assert!(states.iter().all(|s| s.2));

    // The series switch is off by default: the same talk makes suggestions only.
    let g = Fx::new().await;
    series(&g, &TEAM).await;
    sqlx::query("UPDATE meetings.series SET auto_create_tasks = false")
        .execute(g.test.admin())
        .await
        .unwrap();
    let mut out = growth_insights();
    out["action_items"] = json!([owned(
        "Ship the pricing page",
        "p2",
        "self_commitment",
        Some(0.99),
        "s0002"
    )]);
    g.process(&NoteSpec::growth("not_aaa", "evt-m_1"), out)
        .await;
    assert_eq!(
        g.tasks.created_titled("Ship the pricing page").mode,
        Some(Mode::Suggest)
    );
}

/// Inserts one confident internal item into `meeting` and sends what Tasks is owed.
async fn send_confident_item(f: &Fx, meeting: Uuid) {
    sqlx::query(
        "INSERT INTO meetings.action_item (id, meeting_id, text, suggested_owner_user_id, \
           owner_basis, owner_confidence, owner_side) \
         VALUES ($1, $2, 'Ship the pricing page', $3, 'self_commitment', 0.95, 'internal')",
    )
    .bind(Uuid::now_v7())
    .bind(meeting)
    .bind(user(2).as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    wrapt_meetings::suggest_tasks(&f.deps, meeting)
        .await
        .unwrap();
}

#[tokio::test]
async fn never_for_external_or_private() {
    // Control: an internal, standard meeting creates.
    let f = Fx::new().await;
    series(&f, &TEAM).await;
    let meeting = f.meeting_for_event("evt-m_1").await.unwrap();
    send_confident_item(&f, meeting).await;
    assert_eq!(f.tasks.created()[0].mode, Some(Mode::Create));

    // An external meeting only suggests.
    let g = Fx::new().await;
    series(
        &g,
        &[
            ("ada@wrapt.example", "accepted"),
            ("ben@wrapt.example", "accepted"),
            ("pat@northwind.example", "accepted"),
        ],
    )
    .await;
    let meeting = g.meeting_for_event("evt-m_1").await.unwrap();
    assert_eq!(
        g.meeting(meeting).await.get::<String, _>("kind"),
        "external"
    );
    send_confident_item(&g, meeting).await;
    assert_eq!(g.tasks.created()[0].mode, Some(Mode::Suggest));

    // So does a private one.
    let h = Fx::new().await;
    series(&h, &TEAM).await;
    let meeting = h.meeting_for_event("evt-m_1").await.unwrap();
    sqlx::query(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
    )
    .bind(meeting)
    .execute(h.test.admin())
    .await
    .unwrap();
    send_confident_item(&h, meeting).await;
    assert_eq!(h.tasks.created()[0].mode, Some(Mode::Suggest));
}

#[tokio::test]
async fn auto_create_and_its_fallback_carry_the_meetings_project() {
    use wrapt_tasks_api::TasksError;
    let f = Fx::new().await;
    let beta = super::project_reads::project(&f, "beta", false).await;
    f.projects.isolation(true);
    series(&f, &TEAM).await;
    let meeting = f.meeting_for_event("evt-m_1").await.unwrap();
    sqlx::query("UPDATE meetings.meeting SET project_id = $2 WHERE id = $1")
        .bind(meeting)
        .bind(beta)
        .execute(f.test.admin())
        .await
        .unwrap();
    send_confident_item(&f, meeting).await;
    let sent = f.tasks.created();
    assert_eq!(sent[0].mode, Some(Mode::Create));
    assert_eq!(sent[0].project, Some(beta.to_string()));

    // Tasks refuses the create outright: the fallback suggestion keeps the project.
    let g = Fx::new().await;
    let gamma = super::project_reads::project(&g, "gamma", false).await;
    g.projects.isolation(true);
    series(&g, &TEAM).await;
    let meeting = g.meeting_for_event("evt-m_1").await.unwrap();
    sqlx::query("UPDATE meetings.meeting SET project_id = $2 WHERE id = $1")
        .bind(meeting)
        .bind(gamma)
        .execute(g.test.admin())
        .await
        .unwrap();
    g.tasks
        .create_errors
        .lock()
        .unwrap()
        .push_back(TasksError::Forbidden);
    send_confident_item(&g, meeting).await;
    let sent = g.tasks.created();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].mode, Some(Mode::Create));
    assert_eq!(sent[1].mode, Some(Mode::Suggest));
    assert_eq!(sent[0].project, Some(gamma.to_string()));
    assert_eq!(sent[1].project, Some(gamma.to_string()));
}
