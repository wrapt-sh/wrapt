//! `meetings.set_recording` and `meetings.add_draft` (CC3 G7, plan D15): who applies, who only
//! proposes, and what the proposal carries. The shell's gate is a recording stand-in here; the
//! assembled app runs the real one (`mcp_meetings.rs`).

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::{Outcome, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use wrapt_meetings::{LateMeetingsTools, mcp_tools};
use wrapt_meetings_api::{RecordDecision, SeriesImportMode};
use wrapt_search_api::{SearchError, SearchRequest, SearchResults, SearchService};

use super::support::ai::growth_insights;
use super::support::google::Cal;
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const ADA: u128 = 1;
const BEN: u128 = 2;

struct NoSearch;

#[async_trait]
impl SearchService for NoSearch {
    async fn query(&self, _cx: &Ctx, _req: SearchRequest) -> Result<SearchResults, SearchError> {
        Err(SearchError::Unavailable)
    }
}

struct Tools(Vec<ToolSpec>);

async fn rec(tools: &Tools, cx: &Ctx, target: &str, action: &str) -> Result<ToolOutput, ToolError> {
    tools
        .call(
            "meetings.set_recording",
            cx,
            json!({"target": target, "action": action}),
        )
        .await
}

impl Tools {
    fn new(f: &Fx) -> Self {
        let late = LateMeetingsTools::new();
        late.set(f.deps.clone(), Arc::new(NoSearch));
        Self(mcp_tools(late))
    }

    async fn call(&self, name: &str, cx: &Ctx, args: Value) -> Result<ToolOutput, ToolError> {
        let spec = self.0.iter().find(|s| s.name == name).expect(name);
        let mut args = args;
        if args.get("idempotency_key").is_none() {
            args["idempotency_key"] = json!(format!("key-{}", Uuid::now_v7()));
        }
        (spec.handler)(ToolCall {
            cx: cx.clone(),
            args,
        })
        .await
    }
}

async fn growth() -> (Fx, Tools) {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let tools = Tools::new(&f);
    (f, tools)
}

async fn state(f: &Fx, key: &str) -> (String, bool) {
    let ada = f.session_with(
        ADA,
        Role::Member,
        &[wrapt_core::principal::DataClass::RecordingsPrivate],
    );
    let d = f.svc.get(&ada, key).await.unwrap();
    (d.row.import.decision.as_str().to_owned(), d.row.private)
}

/// The weekly series of the series tests: 19 to 28 October, three colleagues.
async fn weekly(f: &Fx) -> (Uuid, String) {
    let team = [
        ("ada@wrapt.example", "accepted"),
        ("ben@wrapt.example", "accepted"),
        ("cleo@wrapt.example", "accepted"),
    ];
    let occurrence = |n: u32, day: u32| {
        let start = format!("2026-10-{day:02}T10:00:00Z");
        let end = format!("2026-10-{day:02}T10:30:00Z");
        Cal::new(&format!("evt-w_{n}"), &start, &end)
            .ical("uid-w")
            .instance_of("evt-w", &start)
            .titled("Weekly growth")
            .with_attendees(team.to_vec())
    };
    f.google.set_instances(
        "evt-w",
        [occurrence(1, 21), occurrence(2, 28)]
            .iter()
            .map(Cal::event)
            .collect(),
    );
    f.cal(
        &Cal::new("evt-w", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
            .ical("uid-w")
            .master()
            .titled("Weekly growth"),
    )
    .await;
    f.drain_jobs().await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM meetings.series WHERE ical_uid = 'uid-w'")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let meeting = f.meeting_for_event("evt-w_1").await.unwrap();
    let number: i64 = sqlx::query_scalar("SELECT number FROM meetings.meeting WHERE id = $1")
        .bind(meeting)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    (id, format!("M-{number}"))
}

async fn mode(f: &Fx, id: Uuid) -> SeriesImportMode {
    f.svc
        .get_series(&f.session(ADA, Role::Member), id)
        .await
        .unwrap()
        .row
        .settings
        .import_mode
}

#[tokio::test]
async fn the_three_write_tools_are_in_meetings_write_with_the_write_scope() {
    let tools = Tools(mcp_tools(LateMeetingsTools::new()));
    for name in [
        "meetings.set_recording",
        "meetings.add_draft",
        "meetings.share",
    ] {
        let spec = tools.0.iter().find(|s| s.name == name).expect(name);
        assert_eq!(spec.toolset, Toolset::MeetingsWrite);
        assert_eq!(spec.scopes, ["meetings:write"]);
        assert_eq!(spec.access, wrapt_mcp_api::Access::Write);
    }
    // An unfilled cell fails closed.
    let f = Fx::new().await;
    let error = tools
        .call(
            "meetings.set_recording",
            &f.session(ADA, Role::Member),
            json!({"target": "M-1", "action": "skip"}),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ServiceUnavailable);
}

#[tokio::test]
async fn set_recording_skip_private_import_meeting_and_series() {
    let (f, tools) = growth().await;
    // The owner holds the class that private meetings need to be read.
    let ada = f.session_with(
        ADA,
        Role::Member,
        &[wrapt_core::principal::DataClass::RecordingsPrivate],
    );

    // Private, then standard again.
    let out = tools
        .call(
            "meetings.set_recording",
            &ada,
            json!({"target": "M-1", "action": "private"}),
        )
        .await
        .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
    assert_eq!(out.value["after"], "private");
    assert!(state(&f, "M-1").await.1);
    let out = tools
        .call(
            "meetings.set_recording",
            &ada,
            json!({"target": "M-1", "action": "import"}),
        )
        .await
        .unwrap();
    assert_eq!(out.value["before"], "private");
    assert!(!state(&f, "M-1").await.1);

    // Skip purges the content; import takes the skip back.
    let out = tools
        .call(
            "meetings.set_recording",
            &ada,
            json!({"target": "M-1", "action": "skip", "reason": "personal call"}),
        )
        .await
        .unwrap();
    assert_eq!(out.value["after"], "skip");
    assert_eq!(state(&f, "M-1").await.0, RecordDecision::Skip.as_str());
    assert_eq!(f.count("transcript_segment").await, 0);
    tools
        .call(
            "meetings.set_recording",
            &ada,
            json!({"target": "M-1", "action": "import"}),
        )
        .await
        .unwrap();
    assert_eq!(state(&f, "M-1").await.0, RecordDecision::Import.as_str());

    // Repeating what already holds changes nothing.
    let again = tools
        .call(
            "meetings.set_recording",
            &ada,
            json!({"target": "M-1", "action": "import"}),
        )
        .await
        .unwrap();
    assert_eq!(again.value["before"], again.value["after"]);

    // A series takes the same three words as its import mode.
    let (series, _) = weekly(&f).await;
    for (action, expected) in [
        ("skip", SeriesImportMode::Skip),
        ("private", SeriesImportMode::Private),
        ("import", SeriesImportMode::Default),
    ] {
        tools
            .call(
                "meetings.set_recording",
                &ada,
                json!({"target": series.to_string(), "action": action}),
            )
            .await
            .unwrap();
        assert_eq!(mode(&f, series).await, expected, "{action}");
    }
    assert_eq!(
        tools
            .call(
                "meetings.set_recording",
                &ada,
                json!({"target": Uuid::now_v7().to_string(), "action": "skip"}),
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn set_recording_only_stricter_for_others_meetings() {
    let (f, tools) = growth().await;
    let ben = f.session(BEN, Role::Member);

    // Ben took part in Ada's meeting, which holds content: he may not skip or hide it.
    for action in ["skip", "private"] {
        assert_eq!(
            rec(&tools, &ben, "M-1", action).await.unwrap_err().code,
            ErrorCode::Forbidden,
            "{action}"
        );
    }
    assert_eq!(state(&f, "M-1").await.0, RecordDecision::Import.as_str());

    // A meeting without content yet: any internal participant may skip it, nobody but the owner
    // may make it private, and only the person who skipped (or the owner) takes it back.
    let (series, first) = weekly(&f).await;
    rec(&tools, &ben, &first, "skip").await.unwrap();
    assert_eq!(
        rec(&tools, &ben, &first, "private").await.unwrap_err().code,
        ErrorCode::Forbidden
    );
    rec(&tools, &ben, &first, "import").await.unwrap();

    // A series: an attendee may make the import stricter, never looser.
    rec(&tools, &ben, &series.to_string(), "skip")
        .await
        .unwrap();
    assert_eq!(mode(&f, series).await, SeriesImportMode::Skip);
    assert_eq!(
        rec(&tools, &ben, &series.to_string(), "import")
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    // A colleague who took no part may not touch it either.
    assert_eq!(
        rec(&tools, &f.session(4, Role::Member), "M-1", "skip")
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
}

#[tokio::test]
async fn set_recording_from_loop_is_proposed_not_applied() {
    let (f, tools) = growth().await;
    // An agent for Ada (a loop's run uses the same kind of principal as a thread).
    let agent = f.agent(ADA, &["meetings:write", "meetings:read"], &[]);
    let out = tools
        .call(
            "meetings.set_recording",
            &agent,
            json!({"target": "M-1", "action": "private", "reason": "HR topic"}),
        )
        .await
        .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    assert_eq!(out.value["status"], "proposed");
    assert_eq!(out.value["proposal"], "PC-1");
    let draft = f.proposals.only_draft();
    assert_eq!(draft.kind, "meetings.set_recording");
    assert!(draft.review_required, "agents always get human review");
    assert_eq!(draft.target_ref.unwrap().to_string(), "M-1");
    assert_eq!(draft.payload["action"], "private");
    assert_eq!(draft.rationale_md.as_deref(), Some("HR topic"));
    // Nothing changed.
    assert!(!state(&f, "M-1").await.1);

    // A series is filed against an occurrence the agent can see.
    let (series, first) = weekly(&f).await;
    f.proposals.drafts.lock().unwrap().clear();
    let out = tools
        .call(
            "meetings.set_recording",
            &agent,
            json!({"target": series.to_string(), "action": "skip", "idempotency_key": "same"}),
        )
        .await
        .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    let draft = f.proposals.only_draft();
    assert!(draft.review_required);
    assert_eq!(draft.payload["series"], series.to_string());
    assert!(
        [first.clone(), "M-3".into(), "M-2".into()]
            .contains(&draft.target_ref.unwrap().to_string())
    );
    assert_eq!(mode(&f, series).await, SeriesImportMode::Default);

    // The same request again replays: one identity; another request under the key does not.
    let key1 = draft.idempotency_key;
    f.proposals.drafts.lock().unwrap().clear();
    tools
        .call(
            "meetings.set_recording",
            &agent,
            json!({"target": series.to_string(), "action": "skip", "idempotency_key": "same"}),
        )
        .await
        .unwrap();
    assert_eq!(f.proposals.only_draft().idempotency_key, key1);

    // What already holds is not proposed again.
    f.proposals.drafts.lock().unwrap().clear();
    let same = tools
        .call(
            "meetings.set_recording",
            &agent,
            json!({"target": "M-1", "action": "import"}),
        )
        .await
        .unwrap();
    assert_eq!(same.value["status"], "unchanged");
    assert!(f.proposals.drafts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn add_draft_creates_proposal_reviewed_by_owner_with_meeting_acl() {
    let (f, tools) = growth().await;
    let ben = f.session(BEN, Role::Member);
    let out = tools
        .call(
            "meetings.add_draft",
            &ben,
            json!({"meeting": "M-1", "title": "Follow-up to the team", "body_md": "Thanks all.\n\n- ship the pricing page"}),
        )
        .await
        .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    let draft = f.proposals.only_draft();
    assert_eq!(draft.kind, "meetings.add_draft");
    assert!(draft.review_required);
    // The owner reviews it.
    assert_eq!(draft.reviewers, vec![user(ADA)]);
    // A patch of the meeting: its access rules are the meeting's own, never wider.
    assert_eq!(draft.target_ref.unwrap().to_string(), "M-1");
    assert!(draft.acl.is_none());
    assert_eq!(draft.payload["title"], "Follow-up to the team");

    // A meeting the caller cannot read is not found; bad input is invalid.
    let guest = f.session(5, Role::Guest);
    assert_eq!(
        tools
            .call(
                "meetings.add_draft",
                &guest,
                json!({"meeting": "M-1", "title": "x", "body_md": "y"}),
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    for args in [
        json!({"meeting": "M-1", "title": " ", "body_md": "y"}),
        json!({"meeting": "M-1", "title": "x", "body_md": ""}),
        json!({"meeting": "nope", "title": "x", "body_md": "y"}),
        json!({"meeting": "M-1", "title": "x".repeat(256), "body_md": "y"}),
    ] {
        assert_eq!(
            tools
                .call("meetings.add_draft", &ben, args)
                .await
                .unwrap_err()
                .code,
            ErrorCode::ValidationFailed
        );
    }
    assert_eq!(f.proposals.drafts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn share_is_always_a_proposal_even_for_a_persons_own_token() {
    let (f, tools) = growth().await;
    let ada = f.session(ADA, Role::Member);
    let out = tools
        .call(
            "meetings.share",
            &ada,
            json!({"meeting": "M-1", "target_project": "beta"}),
        )
        .await
        .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    let draft = f.proposals.only_draft();
    assert_eq!(draft.kind, "meetings.share");
    assert!(draft.review_required);
    assert_eq!(draft.target_ref.unwrap().to_string(), "M-1");
    assert_eq!(draft.payload["project"], "beta");
    // Nothing was shared by asking.
    let shared: i64 = sqlx::query_scalar("SELECT count(*) FROM meetings.meeting_project")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(shared, 0);
    // Bad input is invalid; a meeting the caller cannot read is not found.
    for args in [
        json!({"meeting": "nope", "project": "beta"}),
        json!({"meeting": "M-1", "target_project": " "}),
    ] {
        assert_eq!(
            tools
                .call("meetings.share", &ada, args)
                .await
                .unwrap_err()
                .code,
            ErrorCode::ValidationFailed
        );
    }
    let guest = f.session(5, Role::Guest);
    assert_eq!(
        tools
            .call(
                "meetings.share",
                &guest,
                json!({"meeting": "M-1", "target_project": "beta"}),
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(f.proposals.drafts.lock().unwrap().len(), 1);
}
