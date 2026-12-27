//! The Meetings MCP toolset (CC2a G5.5, plan D18): six read tools over the service and the
//! search service, with untrusted wrapping, bounded results and the caller's own visibility.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_core::principal::{DataClass, Role};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::{Access, ToolCall, ToolError, ToolSpec, Toolset};
use wrapt_meetings::{LateMeetingsTools, mcp_tools, person_facet};
use wrapt_meetings_api::MeetingVisibility;
use wrapt_meetings_api::dto::PatchMeeting;
use wrapt_search_api::{
    Chip, Highlights, SearchError, SearchGroup, SearchHit, SearchRequest, SearchResults,
    SearchService,
};

use super::support::ai::{growth_insights, no_topics};
use super::support::notes::{CLEO, Line, NoteSpec, Who};
use super::support::{Fx, user};

const ADA: u128 = 1;
const BEN: u128 = 2;
const DEV: u128 = 4;
const CLASS: &[DataClass] = &[DataClass::RecordingsPrivate];
const READ: &[&str] = &["meetings:read", "search:read"];

/// A search service that answers canned hits and records what it was asked.
#[derive(Default)]
pub(super) struct FakeSearch {
    pub(super) asked: Mutex<Vec<SearchRequest>>,
    hits: Mutex<Vec<SearchHit>>,
}

impl FakeSearch {
    fn hit(key: &str, anchor: Option<&str>, snippet: &str) -> SearchHit {
        SearchHit {
            reference: key.to_owned(),
            kind: "meeting".into(),
            title: "Fictional growth sync".into(),
            subtitle: None,
            snippet: Some(snippet.to_owned()),
            anchor: anchor.map(str::to_owned),
            anchor_detail: None,
            highlights: Highlights::default(),
            chip: Chip { status: None },
            more_anchors: Vec::new(),
            score: 1.5,
        }
    }
}

#[async_trait]
impl SearchService for FakeSearch {
    async fn query(&self, _cx: &Ctx, req: SearchRequest) -> Result<SearchResults, SearchError> {
        let limit = req.limit.unwrap_or(20) as usize;
        self.asked.lock().unwrap().push(req);
        let hits = self.hits.lock().unwrap().clone();
        let more = hits.len() > limit;
        let items: Vec<SearchHit> = hits.into_iter().take(limit).collect();
        Ok(SearchResults {
            groups: vec![SearchGroup {
                kind: None,
                total_estimate: u32::try_from(items.len()).unwrap(),
                items,
                next_cursor: more.then(|| "next-page".to_owned()),
            }],
            next_cursor: more.then(|| "next-page".to_owned()),
            truncated: false,
        })
    }
}

pub(super) struct Tools {
    specs: Vec<ToolSpec>,
    pub(super) search: Arc<FakeSearch>,
}

impl Tools {
    pub(super) fn new(f: &Fx) -> Self {
        let late = LateMeetingsTools::new();
        let search = Arc::new(FakeSearch::default());
        late.set(f.deps.clone(), search.clone());
        Self {
            specs: mcp_tools(late),
            search,
        }
    }

    pub(super) fn spec(&self, name: &str) -> &ToolSpec {
        self.specs.iter().find(|s| s.name == name).expect(name)
    }

    pub(super) async fn call(&self, name: &str, cx: &Ctx, args: Value) -> Result<Value, ToolError> {
        let spec = self.specs.iter().find(|s| s.name == name).expect(name);
        (spec.handler)(ToolCall {
            cx: cx.clone(),
            args,
        })
        .await
        .map(|o| o.value)
    }
}

fn chars(value: &Value) -> usize {
    serde_json::to_string(value).unwrap().chars().count()
}

#[tokio::test]
async fn six_read_tools_in_the_meetings_toolset_and_an_unfilled_cell_fails_closed() {
    let all = mcp_tools(LateMeetingsTools::new());
    // The three write tools live in `meetings-write` (CC3 G7, PJ4S); the read toolset is unchanged.
    assert_eq!(all.len(), 9);
    let specs: Vec<ToolSpec> = all
        .into_iter()
        .filter(|s| s.toolset == Toolset::Meetings)
        .collect();
    let mut names: Vec<&str> = specs.iter().map(|s| s.name).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "meetings.get",
            "meetings.get_transcript",
            "meetings.list",
            "meetings.list_action_items",
            "meetings.list_decisions",
            "meetings.search",
        ]
    );
    for spec in &specs {
        assert_eq!(spec.toolset, Toolset::Meetings, "{}", spec.name);
        assert_eq!(spec.access, Access::Read);
        assert!(spec.untrusted_output);
        assert!(spec.data_classes.is_empty());
        assert!(!spec.always_load && !spec.external_channel && !spec.run_scoped);
        assert!(spec.description.chars().count() <= 1000);
        let wanted: &[&str] = if spec.name == "meetings.search" {
            &["meetings:read", "search:read"]
        } else {
            &["meetings:read"]
        };
        assert_eq!(spec.scopes, wanted, "{}", spec.name);
        assert_eq!(spec.expensive, spec.name == "meetings.search");
        let err = (spec.handler)(ToolCall {
            cx: Ctx::system(
                "mcp.meetings.tests",
                Arc::new(wrapt_core::time::SystemClock),
            ),
            args: json!({}),
        })
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ServiceUnavailable, "{}", spec.name);
    }
}

#[tokio::test]
async fn search_asks_for_meetings_in_lexical_mode_with_the_filters_as_facets() {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let tools = Tools::new(&f);
    tools.search.hits.lock().unwrap().push(FakeSearch::hit(
        "M-1",
        Some("M-1@00:00:40"),
        "Then I will update the launch checklist.",
    ));
    let agent = f.agent(ADA, READ, &[]);
    let out = tools
        .call(
            "meetings.search",
            &agent,
            json!({
                "query": "launch checklist",
                "participant": "me",
                "kind": "internal",
                "category": "team",
                "platform": "unknown",
                "theme": "pricing",
                "from": "2026-10-19",
                "to": "2026-10-21",
            }),
        )
        .await
        .unwrap();
    let asked = tools.search.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    let req = &asked[0];
    assert_eq!(req.q, "launch checklist");
    assert_eq!(req.kinds.as_deref(), Some(&["meeting".to_owned()][..]));
    assert_eq!(req.mode, wrapt_search_api::Mode::Lexical);
    let facets = req.facets.clone().unwrap().and;
    let has =
        |field: &str, value: Value| facets.iter().any(|c| c.field == field && c.value == value);
    assert!(has("kind", json!("internal")));
    assert!(has("category", json!("team")));
    assert!(has("platform", json!("unknown")));
    assert!(has(&person_facet(user(ADA).as_uuid()), json!(true)));
    assert!(has("theme_pricing", json!(true)));
    assert!(has(
        "date",
        json!(["2026-10-19", "2026-10-20", "2026-10-21"])
    ));

    let item = &out["items"][0];
    assert_eq!(item["ref"], "M-1");
    assert_eq!(item["title"], "Fictional growth sync");
    assert_eq!(item["anchor"], "M-1@00:00:40");
    assert_eq!(item["score"], 1.5);
    assert!(
        item["occurred_at"]
            .as_str()
            .unwrap()
            .starts_with("2026-10-20T10:00"),
        "{item}"
    );
    // The snippet is a stranger's words.
    assert_eq!(item["snippet"]["trust"], "untrusted");
    assert_eq!(item["snippet"]["source"], "M-1");
    assert_eq!(out["next_cursor"], Value::Null);
    assert_eq!(out["truncated"], false);
}

#[tokio::test]
async fn search_refuses_a_long_date_range_and_pages_with_the_services_cursor() {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let tools = Tools::new(&f);
    let agent = f.agent(ADA, READ, &[]);
    let err = tools
        .call(
            "meetings.search",
            &agent,
            json!({"query": "x", "from": "2026-01-01", "to": "2026-12-31"}),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ValidationFailed);
    {
        let mut hits = tools.search.hits.lock().unwrap();
        for _ in 0..3 {
            hits.push(FakeSearch::hit("M-1", None, "words"));
        }
    }
    let out = tools
        .call(
            "meetings.search",
            &agent,
            json!({"query": "words", "limit": 2}),
        )
        .await
        .unwrap();
    assert_eq!(out["items"].as_array().unwrap().len(), 2);
    assert_eq!(out["next_cursor"], "next-page");
    assert_eq!(out["truncated"], true);
}

#[tokio::test]
async fn an_oversized_search_page_is_cut_to_the_budget() {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let tools = Tools::new(&f);
    {
        let mut hits = tools.search.hits.lock().unwrap();
        for _ in 0..60 {
            hits.push(FakeSearch::hit(
                "M-1",
                Some("M-1@00:00:05"),
                &"w ".repeat(190),
            ));
        }
    }
    let out = tools
        .call(
            "meetings.search",
            &f.agent(ADA, READ, &[]),
            json!({"query": "w", "limit": 60}),
        )
        .await
        .unwrap();
    assert!(chars(&out) <= 24_000, "{}", chars(&out));
    assert!(out["items"].as_array().unwrap().len() < 60);
    assert_eq!(out["truncated"], true);
    assert!(out["next_cursor"].is_string());
}

#[tokio::test]
async fn get_wraps_the_texts_of_the_meeting_as_untrusted_and_carries_no_join_url() {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let tools = Tools::new(&f);
    let out = tools
        .call(
            "meetings.get",
            &f.agent(BEN, &["meetings:read"], &[]),
            json!({"key": "M-1"}),
        )
        .await
        .unwrap();
    assert_eq!(out["key"], "M-1");
    assert_eq!(out["title"], "Fictional growth sync");
    assert_eq!(out["kind"], "internal");
    assert_eq!(out["summary"]["body"]["trust"], "untrusted");
    assert!(
        out["summary"]["body"]["text"]
            .as_str()
            .unwrap()
            .contains("pricing page")
    );
    assert_eq!(out["decisions"][0]["text"]["trust"], "untrusted");
    assert_eq!(out["action_items"][0]["text"]["trust"], "untrusted");
    assert_eq!(out["chapters"][0]["title"]["trust"], "untrusted");
    let text = serde_json::to_string(&out).unwrap().to_lowercase();
    assert!(!text.contains("join"), "{text}");
    assert!(chars(&out) <= 24_000);
    // A key that does not exist is not found.
    let err = tools
        .call(
            "meetings.get",
            &f.agent(BEN, &["meetings:read"], &[]),
            json!({"key": "M-99"}),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn a_huge_summary_is_cut_to_the_budget_and_says_so() {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    f.svc
        .edit_summary(
            &f.session(ADA, Role::Member),
            "M-1",
            wrapt_meetings_api::dto::PatchSummary {
                markdown: "long text ".repeat(9_000),
            },
            None,
        )
        .await
        .unwrap();
    let out = Tools::new(&f)
        .call(
            "meetings.get",
            &f.agent(ADA, &["meetings:read"], &[]),
            json!({"key": "M-1"}),
        )
        .await
        .unwrap();
    assert!(chars(&out) <= 24_000, "{}", chars(&out));
    assert_eq!(out["truncated"], true);
    assert_eq!(out["decisions"].as_array().unwrap().len(), 1);
}

/// A talk of about forty minutes: lines at 0, 10, 20 and 35 minutes, Ben and Cleo speaking.
fn long_talk() -> NoteSpec {
    let line = |who, text, at, secs| Line {
        who,
        text,
        at,
        secs,
    };
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    spec.lines = vec![
        line(
            Who::Named("Ben Example"),
            "Opening about pricing.",
            "2026-10-20T10:00:05Z",
            5,
        ),
        line(
            Who::Named("Cleo Example"),
            "Middle about onboarding.",
            "2026-10-20T10:10:05Z",
            5,
        ),
        line(
            Who::Named("Ben Example"),
            "Later about the roadmap.",
            "2026-10-20T10:20:05Z",
            5,
        ),
        line(
            Who::Named("Cleo Example"),
            "Ending with next steps.",
            "2026-10-20T10:35:05Z",
            5,
        ),
    ];
    spec
}

#[tokio::test]
async fn the_transcript_comes_in_windows_of_at_most_fifteen_minutes_wrapped_as_untrusted() {
    let f = Fx::new().await;
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&long_talk()).await;
    let tools = Tools::new(&f);
    let agent = f.agent(BEN, &["meetings:read"], &[]);

    let first = tools
        .call("meetings.get_transcript", &agent, json!({"key": "M-1"}))
        .await
        .unwrap();
    assert_eq!(first["from_ms"], 0);
    assert_eq!(first["to_ms"], 899_999);
    assert_eq!(first["transcript"]["trust"], "untrusted");
    assert_eq!(first["transcript"]["source"], "M-1@00:00:00");
    let text = first["transcript"]["text"].as_str().unwrap();
    assert!(text.contains("Opening about pricing."), "{text}");
    assert!(text.contains("Middle about onboarding."), "{text}");
    assert!(!text.contains("Later about the roadmap."), "{text}");
    assert!(text.contains("Ben Example"), "{text}");
    assert_eq!(
        first["next_from_ms"], 1_200_000,
        "the next line, not the next quarter hour"
    );
    assert_eq!(first["truncated"], true);

    let second = tools
        .call(
            "meetings.get_transcript",
            &agent,
            json!({"key": "M-1", "from_ms": 1_200_000}),
        )
        .await
        .unwrap();
    let text = second["transcript"]["text"].as_str().unwrap();
    assert!(text.contains("Later about the roadmap."));
    assert!(!text.contains("Middle about onboarding."));
    assert_eq!(second["next_from_ms"], 2_100_000);

    // The last window has no continuation.
    let last = tools
        .call(
            "meetings.get_transcript",
            &agent,
            json!({"key": "M-1", "from_ms": 2_100_000}),
        )
        .await
        .unwrap();
    assert!(
        last["transcript"]["text"]
            .as_str()
            .unwrap()
            .contains("Ending")
    );
    assert_eq!(last["next_from_ms"], Value::Null);
    assert_eq!(last["truncated"], false);

    // A speaker, by name.
    let cleo = tools
        .call(
            "meetings.get_transcript",
            &agent,
            json!({"key": "M-1", "speaker": "cleo example"}),
        )
        .await
        .unwrap();
    let text = cleo["transcript"]["text"].as_str().unwrap();
    assert!(text.contains("Middle about onboarding."));
    assert!(!text.contains("Opening about pricing."));
    let speakers = cleo["speakers"].as_array().unwrap();
    assert!(speakers.iter().any(|s| s["name"] == "Cleo Example"));
}

#[tokio::test]
async fn a_private_meeting_is_visible_to_an_agent_only_with_the_class_and_a_place_on_the_list() {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    f.svc
        .update_meeting(
            &f.session_with(ADA, Role::Member, CLASS),
            "M-1",
            PatchMeeting {
                visibility: Some(MeetingVisibility::Private),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .unwrap();
    let tools = Tools::new(&f);
    for (who, classes, seen) in [
        (BEN, CLASS, true),
        (BEN, &[][..], false),
        (DEV, CLASS, false),
    ] {
        let scopes: &[&str] = if classes.is_empty() {
            &["meetings:read"]
        } else {
            &["meetings:read", "dc:recordings.private"]
        };
        let agent = f.agent(who, scopes, classes);
        for (tool, args) in [
            ("meetings.get", json!({"key": "M-1"})),
            ("meetings.get_transcript", json!({"key": "M-1"})),
        ] {
            let got = tools.call(tool, &agent, args).await;
            assert_eq!(
                got.is_ok(),
                seen,
                "{tool} for user {who} with classes {classes:?}"
            );
            if !seen {
                assert_eq!(got.unwrap_err().code, ErrorCode::NotFound);
            }
        }
        let list = tools
            .call("meetings.list", &agent, json!({}))
            .await
            .unwrap();
        assert_eq!(list["items"].as_array().unwrap().len(), usize::from(seen));
        let decisions = tools
            .call("meetings.list_decisions", &agent, json!({}))
            .await
            .unwrap();
        assert_eq!(
            decisions["items"].as_array().unwrap().len(),
            usize::from(seen)
        );
        let actions = tools
            .call("meetings.list_action_items", &agent, json!({}))
            .await
            .unwrap();
        assert_eq!(
            actions["items"].as_array().unwrap().len(),
            if seen { 2 } else { 0 }
        );
    }
    // Without the scope nothing is readable either.
    let bare = f.agent(BEN, &["tasks:read"], CLASS);
    assert!(
        tools
            .call("meetings.get", &bare, json!({"key": "M-1"}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn lists_default_to_twenty_cap_at_a_hundred_and_continue_with_next_cursor() {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    f.process(&NoteSpec::earlier("not_bbb", "evt-2"), growth_insights())
        .await;
    // Three people, so it is not a private one-on-one.
    let mut quick = NoteSpec::adhoc("not_ccc");
    quick.attendees.push(CLEO);
    f.process(&quick, growth_insights()).await;
    let tools = Tools::new(&f);
    let agent = f.agent(ADA, &["meetings:read"], &[]);

    let all = tools
        .call("meetings.list", &agent, json!({}))
        .await
        .unwrap();
    assert_eq!(all["items"].as_array().unwrap().len(), 3);
    assert_eq!(all["next_cursor"], Value::Null);
    assert_eq!(all["truncated"], false);

    let page = tools
        .call("meetings.list", &agent, json!({"limit": 2}))
        .await
        .unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["truncated"], true);
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let rest = tools
        .call(
            "meetings.list",
            &agent,
            json!({"limit": 2, "cursor": cursor}),
        )
        .await
        .unwrap();
    assert_eq!(rest["items"].as_array().unwrap().len(), 1);
    assert_eq!(rest["next_cursor"], Value::Null);

    for bad in [0, 101] {
        let err = tools
            .call("meetings.list", &agent, json!({"limit": bad}))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed, "limit {bad}");
    }
    let err = tools
        .call("meetings.list", &agent, json!({"cursor": "garbage"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ValidationFailed);

    // Filters reach the service.
    let external = tools
        .call("meetings.list", &agent, json!({"kind": "external"}))
        .await
        .unwrap();
    assert!(external["items"].as_array().unwrap().is_empty());

    // Decisions and action items across meetings, with their meeting.
    sqlx::query(
        "INSERT INTO meetings.decision (id, meeting_id, text, state) \
         SELECT gen_random_uuid(), id, 'Review the pricing page again', 'active' \
         FROM meetings.meeting WHERE number = 2",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    let decisions = tools
        .call("meetings.list_decisions", &agent, json!({"limit": 1}))
        .await
        .unwrap();
    assert_eq!(decisions["items"].as_array().unwrap().len(), 1);
    assert_eq!(decisions["items"][0]["text"]["trust"], "untrusted");
    assert!(
        decisions["items"][0]["meeting"]
            .as_str()
            .unwrap()
            .starts_with("M-")
    );
    assert!(decisions["next_cursor"].is_string());
    let one = tools
        .call("meetings.list_decisions", &agent, json!({"meeting": "M-1"}))
        .await
        .unwrap();
    assert_eq!(one["items"].as_array().unwrap().len(), 1);
    let actions = tools
        .call(
            "meetings.list_action_items",
            &agent,
            json!({"state": "suggested"}),
        )
        .await
        .unwrap();
    let first = &actions["items"][0];
    assert_eq!(first["text"]["trust"], "untrusted");
    assert!(first["meeting"].as_str().unwrap().starts_with("M-"));
}

#[tokio::test]
async fn a_purged_meeting_returns_none_of_its_text_through_the_tools() {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    f.svc
        .skip(
            &f.session(ADA, Role::Member),
            "M-1",
            wrapt_meetings_api::dto::SkipRequest {
                reason: wrapt_meetings_api::SkipReason::Objection,
                objector_participant_id: None,
            },
            None,
        )
        .await
        .unwrap();
    let tools = Tools::new(&f);
    let agent = f.agent(BEN, &["meetings:read"], &[]);
    let mut seen = String::new();
    for (tool, args) in [
        ("meetings.get", json!({"key": "M-1"})),
        ("meetings.list_decisions", json!({})),
        ("meetings.list_action_items", json!({})),
        ("meetings.list", json!({})),
    ] {
        if let Ok(v) = tools.call(tool, &agent, args).await {
            seen.push_str(&v.to_string().to_lowercase());
        }
    }
    assert!(
        tools
            .call("meetings.get_transcript", &agent, json!({"key": "M-1"}))
            .await
            .is_err()
    );
    for word in ["pricing", "checklist", "welcome", "friday"] {
        assert!(!seen.contains(word), "{word}: {seen}");
    }
}

#[tokio::test]
async fn mcp_search_and_list_accept_company_series_language() {
    let f = Fx::new().await;
    let a = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    f.process(&NoteSpec::earlier("not_bbb", "evt-2"), growth_insights())
        .await;
    sqlx::query(
        "INSERT INTO meetings.meeting_company (meeting_id, company_ref, company_id, company_name) \
         VALUES ($1, 'C-12', $2, 'Northwind Example')",
    )
    .bind(a)
    .bind(uuid::Uuid::now_v7())
    .execute(f.test.admin())
    .await
    .unwrap();
    let series = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO meetings.series (id, ical_uid, title, project_id) VALUES ($1, 'uid-w', 'Weekly', '01930000-0000-7000-8000-00000000de01')")
        .bind(series)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.meeting SET series_id = $2 WHERE id = $1")
        .bind(a)
        .bind(series)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.meeting SET languages = ARRAY['de'] WHERE title = 'Fictional earlier sync'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let tools = Tools::new(&f);
    let agent = f.agent(ADA, READ, &[]);

    // The search tool turns the three filters into facets.
    tools
        .call(
            "meetings.search",
            &agent,
            json!({"query": "pricing", "company": "C-12", "series": series, "language": "en"}),
        )
        .await
        .unwrap();
    let asked = tools.search.asked.lock().unwrap().clone();
    let facets = asked[0].facets.clone().unwrap().and;
    let has = |field: &str| {
        facets
            .iter()
            .any(|c| c.field == field && c.value == json!(true))
    };
    assert!(has(&wrapt_meetings::company_facet("C-12")), "{facets:?}");
    assert!(has(&wrapt_meetings::series_facet(series)));
    assert!(has(&wrapt_meetings::language_facet("en")));
    for bad in [
        json!({"query": "x", "company": "northwind"}),
        json!({"query": "x", "series": "not-an-id"}),
        json!({"query": "x", "language": ""}),
    ] {
        assert_eq!(
            tools
                .call("meetings.search", &agent, bad.clone())
                .await
                .unwrap_err()
                .code,
            ErrorCode::ValidationFailed,
            "{bad}"
        );
    }

    // The list tool filters the readable meetings.
    let keys = |out: Value| -> Vec<String> {
        out["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["key"].as_str().unwrap().to_owned())
            .collect()
    };
    let list = |args: Value| {
        let (tools, agent) = (&tools, &agent);
        async move { keys(tools.call("meetings.list", agent, args).await.unwrap()) }
    };
    assert_eq!(list(json!({"company": "C-12"})).await, ["M-1"]);
    assert_eq!(list(json!({"series": series})).await, ["M-1"]);
    assert_eq!(list(json!({"language": "de"})).await, ["M-2"]);
    assert_eq!(
        list(json!({"company": "C-12", "language": "de"})).await,
        Vec::<String>::new()
    );
    assert_eq!(list(json!({})).await.len(), 2);
    assert!(
        tools
            .call("meetings.list", &agent, json!({"company": "northwind"}))
            .await
            .is_err()
    );
    // The schemas name the new members.
    for tool in ["meetings.search", "meetings.list"] {
        let spec = tools.specs.iter().find(|s| s.name == tool).unwrap();
        let schema = serde_json::to_value((spec.input)()).unwrap();
        for member in ["company", "series", "language"] {
            assert!(schema["properties"][member].is_object(), "{tool} {member}");
        }
    }
}
