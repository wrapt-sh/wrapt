//! Who hosts a Zoom meeting (CC3 plan D7, G3): the check job, its answers, the resolver and the
//! Granola import. Synthetic Zoom ids and people at `.example`.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_integrations_api::IntegrationsError;
use wrapt_meetings::ZOOM_HOST_KIND;

use super::support::Fx;
use super::support::google::Cal;
use super::support::integrations::connection;
use super::support::notes::NoteSpec;

const START: &str = "2026-10-21T10:00:00Z";
const END: &str = "2026-10-21T10:30:00Z";
const ZOOM: &str = "81234567890";

fn zoom_event(id: &str) -> Cal {
    Cal::new(id, START, END).zoom(ZOOM)
}

fn connect_zoom(f: &Fx) {
    f.integrations
        .connections
        .lock()
        .unwrap()
        .push(connection("zoom", None, "active"));
}

async fn host_of(f: &Fx, event: &str) -> String {
    sqlx::query_scalar("SELECT zoom_host FROM meetings.calendar_event WHERE event_id = $1")
        .bind(event)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn hosted_by_us(f: &Fx, meeting: Uuid) -> bool {
    f.meeting(meeting).await.get("hosted_by_us")
}

#[tokio::test]
async fn zoom_event_cached_enqueues_host_check_when_configured() {
    let f = Fx::new().await;
    connect_zoom(&f);
    f.zoom.host_answers(Ok(Some(true)));
    f.cal(&zoom_event("evt1")).await;
    let jobs = f.jobs_of(ZOOM_HOST_KIND).await;
    assert_eq!(jobs.len(), 1, "one check per conference");
    assert_eq!(jobs[0].args["conference_key"], format!("zoom:{ZOOM}"));
    assert_eq!(f.zoom.host_checks(), [81_234_567_890]);
    // A Meet event never asks Zoom.
    f.cal(&Cal::new(
        "evt-meet",
        "2026-10-22T10:00:00Z",
        "2026-10-22T10:30:00Z",
    ))
    .await;
    assert_eq!(f.zoom.host_checks().len(), 1);
    // A second copy of the same conference is answered by the same check.
    f.cal(&zoom_event("evt1").by(2)).await;
    assert_eq!(host_of(&f, "evt1").await, "ours");
}

#[tokio::test]
async fn host_check_found_ours_not_found_foreign_error_unknown() {
    let f = Fx::new().await;
    connect_zoom(&f);
    f.zoom.host_answers(Ok(Some(true)));
    f.cal(&zoom_event("evt-ours")).await;
    assert_eq!(host_of(&f, "evt-ours").await, "ours");
    let checked: Option<wrapt_core::Timestamp> = sqlx::query_scalar(
        "SELECT zoom_host_checked_at FROM meetings.calendar_event WHERE event_id = 'evt-ours'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(checked.is_some());

    f.zoom.host_answers(Ok(Some(false)));
    f.cal(
        &Cal::new(
            "evt-foreign",
            "2026-10-22T10:00:00Z",
            "2026-10-22T10:30:00Z",
        )
        .zoom("82222222222"),
    )
    .await;
    assert_eq!(host_of(&f, "evt-foreign").await, "foreign");

    // Zoom cannot tell, or fails: the answer stays unknown and the job waits for a retry.
    f.zoom.host_answers(Ok(None));
    f.cal(
        &Cal::new("evt-unsure", "2026-10-23T10:00:00Z", "2026-10-23T10:30:00Z").zoom("83333333333"),
    )
    .await;
    assert_eq!(host_of(&f, "evt-unsure").await, "unknown");
    f.zoom
        .host_answers(Err(IntegrationsError::ProviderUnavailable));
    f.cal(
        &Cal::new("evt-down", "2026-10-24T10:00:00Z", "2026-10-24T10:30:00Z").zoom("84444444444"),
    )
    .await;
    assert_eq!(host_of(&f, "evt-down").await, "unknown");
    // Back online, the retries (after the backoff) give the answers.
    f.zoom.host_answers(Ok(Some(true)));
    f.drain_jobs().await;
    assert_eq!(host_of(&f, "evt-unsure").await, "ours");
    assert_eq!(host_of(&f, "evt-down").await, "ours");
}

#[tokio::test]
async fn changed_host_requeues_resolver() {
    let f = Fx::new().await;
    connect_zoom(&f);
    f.zoom.host_answers(Ok(Some(false)));
    f.cal(&zoom_event("evt1")).await;
    let id = f.live_meetings().await[0];
    assert!(
        !hosted_by_us(&f, id).await,
        "Zoom says the meeting is not in our account"
    );

    // The meeting is later found in our account: the answer changes and the resolver runs again.
    f.zoom.host_answers(Ok(Some(true)));
    f.enqueue(
        ZOOM_HOST_KIND,
        json!({"conference_key": format!("zoom:{ZOOM}")}),
    )
    .await;
    f.drain_jobs_now().await;
    assert_eq!(host_of(&f, "evt1").await, "ours");
    assert!(
        hosted_by_us(&f, id).await,
        "the resolver applied the new answer"
    );

    // The same answer again re-queues nothing.
    let resolvers = f.jobs_of(wrapt_meetings::CALENDAR_EVENT_KIND).await.len();
    f.enqueue(
        ZOOM_HOST_KIND,
        json!({"conference_key": format!("zoom:{ZOOM}")}),
    )
    .await;
    f.drain_jobs_now().await;
    assert_eq!(
        f.jobs_of(wrapt_meetings::CALENDAR_EVENT_KIND).await.len(),
        resolvers
    );
}

#[tokio::test]
async fn resolver_and_import_use_zoom_host_when_known_else_domain() {
    // Unknown: the organiser's domain decides (Ada is internal).
    let f = Fx::new().await;
    f.set_setting("meetings.rules.import_hosted_by_others", json!(false))
        .await;
    f.cal(&zoom_event("evt1")).await;
    let id = f.live_meetings().await[0];
    assert!(hosted_by_us(&f, id).await);
    assert_eq!(
        f.meeting(id).await.get::<String, _>("record_decision"),
        "import"
    );

    // Foreign: not ours, and the rule "hosted by others" skips it.
    let g = Fx::new().await;
    connect_zoom(&g);
    g.set_setting("meetings.rules.import_hosted_by_others", json!(false))
        .await;
    g.zoom.host_answers(Ok(Some(false)));
    g.cal(&zoom_event("evt1")).await;
    let id = g.live_meetings().await[0];
    assert!(!hosted_by_us(&g, id).await);
    let row = g.meeting(id).await;
    assert_eq!(row.get::<String, _>("record_decision"), "skip");
    assert_eq!(
        row.get::<Option<String>, _>("decision_reason").as_deref(),
        Some("hosted_by_others")
    );

    // The import of a note of that event reads the same answer.
    let h = Fx::new().await;
    connect_zoom(&h);
    h.zoom.host_answers(Ok(Some(false)));
    h.cal(&zoom_event("evt-note")).await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-note");
    spec.event.as_mut().unwrap().start = START;
    spec.event.as_mut().unwrap().end = END;
    h.put_and_sync(&spec).await;
    let id = h.meeting_of_note("not_aaa").await;
    assert!(!hosted_by_us(&h, id).await);
}

#[tokio::test]
async fn not_configured_no_job() {
    let f = Fx::new().await;
    // No Zoom connection: nothing to ask.
    f.cal(&zoom_event("evt1")).await;
    assert!(f.jobs_of(ZOOM_HOST_KIND).await.is_empty());
    assert!(f.zoom.host_checks().is_empty());
    assert_eq!(host_of(&f, "evt1").await, "unknown");
    // A connection that needs a new sign-in is not configured either.
    f.integrations
        .connections
        .lock()
        .unwrap()
        .push(connection("zoom", None, "needs_reauth"));
    f.cal(&zoom_event("evt1").updated("2026-10-20T09:00:00Z"))
        .await;
    assert!(f.jobs_of(ZOOM_HOST_KIND).await.is_empty());
}
