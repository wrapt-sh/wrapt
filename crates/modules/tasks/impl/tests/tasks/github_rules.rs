//! The GitHub status rules R1 to R4 (ADR-0035 Decision 5, plan D5) and the `tasks.github`
//! setting (plan D4): the full status x trigger matrix, switches, done branches.
use serde_json::{Value, json};
use wrapt_tasks::github::rules::{
    CauseEvent, Decision, Input, PrAction, PrState, Rule, Trigger, decide,
};
use wrapt_tasks::github::settings::{GITHUB, GithubSettings};
use wrapt_tasks_api::TaskStatus;

const STATUSES: [TaskStatus; 7] = [
    TaskStatus::Suggested,
    TaskStatus::Backlog,
    TaskStatus::Todo,
    TaskStatus::InProgress,
    TaskStatus::InReview,
    TaskStatus::Done,
    TaskStatus::Canceled,
];
const REPO: &str = "acme-example/app";

fn settings(value: &Value) -> GithubSettings {
    let spec = wrapt_tasks::settings()
        .into_iter()
        .find(|s| s.key() == "tasks.github")
        .unwrap();
    spec.decode(value)
        .unwrap()
        .downcast::<GithubSettings>()
        .unwrap()
        .clone()
}

fn pr<'a>(action: PrAction, state: PrState, stored: Option<PrState>, base: &'a str) -> Trigger<'a> {
    Trigger::PullRequest {
        action,
        state,
        stored,
        base_ref: base,
    }
}

fn run(
    s: &GithubSettings,
    status: TaskStatus,
    trigger: Trigger<'_>,
    closing: bool,
    other_open: bool,
) -> Decision {
    decide(&Input {
        settings: s,
        repo: REPO,
        default_branch: "main",
        status,
        closing,
        other_open_closing: other_open,
        trigger,
    })
}

/// Symbols per status in [suggested, backlog, todo, in_progress, in_review, done, canceled]:
/// `-` nothing, `P` to in_progress (R1), `R` to in_review (R2), `D` to done (R3), `N` the R4
/// notice.
fn expect(code: &str) -> Vec<Decision> {
    assert_eq!(code.len(), 7);
    code.chars()
        .map(|c| match c {
            '-' => Decision::Nothing,
            'N' => Decision::ClosedUnmergedNotice,
            'P' => mv(TaskStatus::InProgress, Rule::Started),
            'R' => mv(TaskStatus::InReview, Rule::InReview),
            'D' => mv(TaskStatus::Done, Rule::Done),
            other => panic!("{other}"),
        })
        .collect()
}

/// The decision with its cause event blanked: the matrix checks status and rule, the events are
/// checked separately.
fn mv(to: TaskStatus, rule: Rule) -> Decision {
    Decision::Move {
        to,
        rule,
        event: CauseEvent::Opened,
    }
}
fn blank(d: Decision) -> Decision {
    match d {
        Decision::Move { to, rule, .. } => mv(to, rule),
        other => other,
    }
}

#[test]
fn every_status_against_every_trigger() {
    use PrAction::{Closed, Opened, Other, ReadyForReview, ReviewRequested};
    use PrState::{Closed as ClosedS, Draft, Merged, Open};
    let s = GithubSettings::default();
    let triggers: Vec<(&str, Trigger<'_>, &str)> = vec![
        ("branch created", Trigger::BranchCreated, "-PP----"),
        ("opened draft", pr(Opened, Draft, None, "main"), "-PP----"),
        ("opened", pr(Opened, Open, None, "main"), "-RRR---"),
        (
            "ready for review",
            pr(ReadyForReview, Open, Some(Draft), "main"),
            "-RRR---",
        ),
        (
            "review requested",
            pr(ReviewRequested, Open, Some(Open), "main"),
            "-RRR---",
        ),
        (
            "merged into main",
            pr(Closed, Merged, Some(Open), "main"),
            "-DDDD--",
        ),
        (
            "merged into a feature branch",
            pr(Closed, Merged, Some(Open), "feature/x"),
            "-------",
        ),
        (
            "late opened delivery, PR merged",
            pr(Opened, Merged, None, "main"),
            "-DDDD--",
        ),
        (
            "closed unmerged",
            pr(Closed, ClosedS, Some(Open), "main"),
            "----N--",
        ),
        (
            "manual link draft",
            Trigger::ManualLink {
                state: Draft,
                base_ref: "main",
            },
            "-PP----",
        ),
        (
            "manual link open",
            Trigger::ManualLink {
                state: Open,
                base_ref: "main",
            },
            "-RRR---",
        ),
        (
            "manual link merged",
            Trigger::ManualLink {
                state: Merged,
                base_ref: "main",
            },
            "-DDDD--",
        ),
        (
            "manual link merged into a feature branch",
            Trigger::ManualLink {
                state: Merged,
                base_ref: "feature/x",
            },
            "-------",
        ),
        (
            "manual link closed",
            Trigger::ManualLink {
                state: ClosedS,
                base_ref: "main",
            },
            "-------",
        ),
        (
            "missed: draft to merged",
            pr(Other, Merged, Some(Draft), "main"),
            "-DDDD--",
        ),
        (
            "missed: open to merged",
            pr(Other, Merged, Some(Open), "main"),
            "-DDDD--",
        ),
        (
            "missed: open to closed",
            pr(Other, ClosedS, Some(Open), "main"),
            "----N--",
        ),
        (
            "missed: draft to closed",
            pr(Other, ClosedS, Some(Draft), "main"),
            "----N--",
        ),
        (
            "missed: draft to open",
            pr(Other, Open, Some(Draft), "main"),
            "-RRR---",
        ),
        (
            "reopened: closed to open",
            pr(Other, Open, Some(ClosedS), "main"),
            "-------",
        ),
        (
            "closed to merged is not a missed transition",
            pr(Other, Merged, Some(ClosedS), "main"),
            "-------",
        ),
        (
            "merged again",
            pr(Other, Merged, Some(Merged), "main"),
            "-------",
        ),
        (
            "synchronize, unchanged open",
            pr(Other, Open, Some(Open), "main"),
            "-------",
        ),
        (
            "converted to draft",
            pr(Other, Draft, Some(Open), "main"),
            "-------",
        ),
        (
            "ready for review on a closed PR",
            pr(ReadyForReview, ClosedS, Some(Open), "main"),
            "----N--",
        ),
        ("backfill", Trigger::Backfill, "-------"),
    ];
    for (name, trigger, code) in triggers {
        let want = expect(code);
        for (status, want) in STATUSES.into_iter().zip(want) {
            let got = blank(run(&s, status, trigger, true, false));
            assert_eq!(got, want, "{name} on {status:?}");
        }
    }
}

#[test]
fn the_cause_event_names_what_happened() {
    use PrAction::{Closed, Opened, Other, ReadyForReview, ReviewRequested};
    use PrState::{Draft, Merged, Open};
    let s = GithubSettings::default();
    let event = |status, trigger| match run(&s, status, trigger, true, false) {
        Decision::Move { event, .. } => event,
        other => panic!("{other:?}"),
    };
    let todo = TaskStatus::Todo;
    assert_eq!(
        event(todo, Trigger::BranchCreated),
        CauseEvent::BranchCreated
    );
    assert_eq!(
        event(todo, pr(Opened, Draft, None, "main")),
        CauseEvent::Opened
    );
    assert_eq!(
        event(todo, pr(Opened, Open, None, "main")),
        CauseEvent::Opened
    );
    assert_eq!(
        event(todo, pr(ReadyForReview, Open, Some(Draft), "main")),
        CauseEvent::ReadyForReview
    );
    assert_eq!(
        event(todo, pr(ReviewRequested, Open, None, "main")),
        CauseEvent::ReviewRequested
    );
    assert_eq!(
        event(todo, pr(Closed, Merged, Some(Open), "main")),
        CauseEvent::Merged
    );
    assert_eq!(
        event(todo, pr(Other, Merged, Some(Open), "main")),
        CauseEvent::Reconciled
    );
    assert_eq!(
        event(todo, pr(Other, Open, Some(Draft), "main")),
        CauseEvent::Reconciled
    );
    assert_eq!(
        event(
            todo,
            Trigger::ManualLink {
                state: Open,
                base_ref: "main"
            }
        ),
        CauseEvent::Linked
    );
}

#[test]
fn explicit_non_closing_links_never_trigger() {
    let s = GithubSettings::default();
    for status in STATUSES {
        for trigger in [
            Trigger::BranchCreated,
            pr(PrAction::Opened, PrState::Open, None, "main"),
            pr(
                PrAction::Closed,
                PrState::Merged,
                Some(PrState::Open),
                "main",
            ),
            pr(
                PrAction::Closed,
                PrState::Closed,
                Some(PrState::Open),
                "main",
            ),
            Trigger::ManualLink {
                state: PrState::Merged,
                base_ref: "main",
            },
        ] {
            assert_eq!(run(&s, status, trigger, false, false), Decision::Nothing);
        }
    }
}

#[test]
fn another_open_closing_pull_request_holds_done_and_the_notice_only() {
    let s = GithubSettings::default();
    let merged = pr(
        PrAction::Closed,
        PrState::Merged,
        Some(PrState::Open),
        "main",
    );
    let closed = pr(
        PrAction::Closed,
        PrState::Closed,
        Some(PrState::Open),
        "main",
    );
    assert_eq!(
        run(&s, TaskStatus::InReview, merged, true, true),
        Decision::Nothing
    );
    assert_eq!(
        run(&s, TaskStatus::InReview, closed, true, true),
        Decision::Nothing
    );
    // R1 and R2 do not look at other pull requests.
    let opened = pr(PrAction::Opened, PrState::Open, None, "main");
    assert!(matches!(
        run(&s, TaskStatus::Todo, opened, true, true),
        Decision::Move {
            rule: Rule::InReview,
            ..
        }
    ));
    assert!(matches!(
        run(&s, TaskStatus::Todo, Trigger::BranchCreated, true, true),
        Decision::Move {
            rule: Rule::Started,
            ..
        }
    ));
}

#[test]
fn each_switch_turns_off_only_its_rule_globally() {
    use PrAction::{Closed, Opened};
    let cases: [(&str, Rule, Trigger<'_>, TaskStatus); 4] = [
        (
            "started",
            Rule::Started,
            Trigger::BranchCreated,
            TaskStatus::Todo,
        ),
        (
            "in_review",
            Rule::InReview,
            pr(Opened, PrState::Open, None, "main"),
            TaskStatus::Todo,
        ),
        (
            "done",
            Rule::Done,
            pr(Closed, PrState::Merged, Some(PrState::Open), "main"),
            TaskStatus::InReview,
        ),
        (
            "closed_unmerged",
            Rule::ClosedUnmerged,
            pr(Closed, PrState::Closed, Some(PrState::Open), "main"),
            TaskStatus::InReview,
        ),
    ];
    for (name, rule, trigger, status) in cases {
        let off = settings(&json!({"rules": {name: false}}));
        assert!(!off.rule_enabled(rule, REPO));
        assert_eq!(
            run(&off, status, trigger, true, false),
            Decision::Nothing,
            "{name}"
        );
        // The other rules keep working with this one off.
        for (other, _, other_trigger, other_status) in cases {
            if other != name {
                assert_ne!(
                    run(&off, other_status, other_trigger, true, false),
                    Decision::Nothing,
                    "{other} with {name} off"
                );
            }
        }
        assert_ne!(
            run(&GithubSettings::default(), status, trigger, true, false),
            Decision::Nothing,
            "{name} defaults on"
        );
    }
}

#[test]
fn a_repository_value_overrides_the_global_one_either_way() {
    let off_for_repo =
        settings(&json!({"repos": {"Acme-Example/App": {"rules": {"done": false}}}}));
    let merged = pr(
        PrAction::Closed,
        PrState::Merged,
        Some(PrState::Open),
        "main",
    );
    assert_eq!(
        run(&off_for_repo, TaskStatus::InReview, merged, true, false),
        Decision::Nothing
    );
    let other = decide(&Input {
        settings: &off_for_repo,
        repo: "acme-example/other",
        default_branch: "main",
        status: TaskStatus::InReview,
        closing: true,
        other_open_closing: false,
        trigger: merged,
    });
    assert!(matches!(
        other,
        Decision::Move {
            rule: Rule::Done,
            ..
        }
    ));

    let on_for_repo = settings(&json!({
        "rules": {"started": false, "in_review": false, "done": false, "closed_unmerged": false},
        "repos": {"acme-example/app": {"rules": {"started": true, "in_review": true, "done": true, "closed_unmerged": true}}}
    }));
    for rule in [
        Rule::Started,
        Rule::InReview,
        Rule::Done,
        Rule::ClosedUnmerged,
    ] {
        assert!(on_for_repo.rule_enabled(rule, "ACME-example/APP"));
        assert!(!on_for_repo.rule_enabled(rule, "acme-example/other"));
    }
}

#[test]
fn done_branches_default_to_the_default_branch_and_take_glob_patterns() {
    let s = GithubSettings::default();
    assert!(s.done_branch_matches(REPO, "main", "main"));
    assert!(!s.done_branch_matches(REPO, "main", "develop"));
    assert!(s.done_branch_matches(REPO, "develop", "develop"));

    let s =
        settings(&json!({"repos": {"acme-example/app": {"done_branches": ["main", "release/*"]}}}));
    assert!(s.done_branch_matches(REPO, "trunk", "main"));
    assert!(s.done_branch_matches(REPO, "trunk", "release/2.1"));
    assert!(s.done_branch_matches("ACME-example/App", "trunk", "release/2.1"));
    assert!(
        !s.done_branch_matches(REPO, "trunk", "trunk"),
        "patterns replace the default"
    );
    assert!(!s.done_branch_matches(REPO, "trunk", "releases/2"));
    // Another repository keeps the default.
    assert!(s.done_branch_matches("acme-example/other", "trunk", "trunk"));
    assert!(!s.done_branch_matches("acme-example/other", "trunk", "main"));

    let merged = |base| pr(PrAction::Closed, PrState::Merged, Some(PrState::Open), base);
    assert!(matches!(
        run(&s, TaskStatus::InReview, merged("release/2.1"), true, false),
        Decision::Move {
            rule: Rule::Done,
            ..
        }
    ));
    assert_eq!(
        run(&s, TaskStatus::InReview, merged("feature/x"), true, false),
        Decision::Nothing
    );
}

#[test]
fn defaults_have_every_rule_on_and_nobody_mapped() {
    let s = GITHUB.default_value();
    assert_eq!(s, settings(&json!({})));
    for rule in [
        Rule::Started,
        Rule::InReview,
        Rule::Done,
        Rule::ClosedUnmerged,
    ] {
        assert!(s.rule_enabled(rule, REPO));
    }
    assert!(s.handle_for("maya-example").is_none());
    assert!(s.repos.is_empty() && s.people.is_empty());
}

#[test]
fn people_map_logins_to_handles_case_insensitively() {
    let s = settings(&json!({"people": {"Maya-Example": "@maya"}}));
    assert_eq!(s.handle_for("maya-example"), Some("@maya"));
    assert_eq!(s.handle_for("MAYA-EXAMPLE"), Some("@maya"));
    assert_eq!(s.handle_for("noah-example"), None);
}

fn refused(value: &Value) -> Vec<(String, String)> {
    let spec = wrapt_tasks::settings()
        .into_iter()
        .find(|s| s.key() == "tasks.github")
        .unwrap();
    spec.decode(value)
        .err()
        .unwrap_or_else(|| panic!("accepted: {value}"))
        .into_iter()
        .map(|e| (e.pointer, e.code))
        .collect()
}

#[test]
fn the_setting_is_admin_only_and_hidden_from_clients() {
    let spec = wrapt_tasks::settings()
        .into_iter()
        .find(|s| s.key() == "tasks.github")
        .unwrap();
    assert!(spec.admin_only());
    assert_eq!(
        spec.default_json(),
        &json!({"rules": {"started": true, "in_review": true, "done": true, "closed_unmerged": true}, "repos": {}, "people": {}})
    );
}

#[test]
fn validation_refuses_bad_repositories_patterns_people_and_unknown_members() {
    for key in [
        "app",
        "acme-example/",
        "/app",
        "acme example/app",
        "acme-example/app/x",
        "",
    ] {
        let errors = refused(&json!({"repos": {key: {}}}));
        assert!(
            errors.iter().any(|(_, code)| code == "invalid_repository"),
            "{key}: {errors:?}"
        );
    }
    let many: Vec<String> = (0..21).map(|n| format!("release/{n}")).collect();
    let errors = refused(&json!({"repos": {"acme-example/app": {"done_branches": many}}}));
    assert_eq!(errors[0].1, "too_many_patterns");
    assert_eq!(errors[0].0, "/value/repos/acme-example~1app/done_branches");
    let twenty: Vec<String> = (0..20).map(|n| format!("release/{n}")).collect();
    settings(&json!({"repos": {"acme-example/app": {"done_branches": twenty}}}));
    for pattern in ["", "   "] {
        let errors = refused(&json!({"repos": {"acme-example/app": {"done_branches": [pattern]}}}));
        assert_eq!(errors[0].1, "empty_pattern");
    }
    for handle in [
        "maya",
        "@",
        "@ma!ya",
        "@-x",
        "@ma ya",
        &format!("@{}", "a".repeat(40)),
    ] {
        let value = json!({"people": {"maya-example": handle}});
        let errors = refused(&value);
        assert!(
            errors.iter().any(|(_, c)| c == "invalid_handle"),
            "{handle}: {errors:?}"
        );
    }
    for login in ["", "maya_example", "maya example", "maya/example"] {
        let errors = refused(&json!({"people": {login: "@maya"}}));
        assert!(
            errors.iter().any(|(_, c)| c == "invalid_login"),
            "{login}: {errors:?}"
        );
    }
    let people: serde_json::Map<String, Value> = (0..501)
        .map(|n| (format!("user-{n}"), json!("@maya")))
        .collect();
    assert_eq!(refused(&json!({"people": people}))[0].1, "too_many_people");
    let people: serde_json::Map<String, Value> = (0..500)
        .map(|n| (format!("user-{n}"), json!("@maya")))
        .collect();
    settings(&json!({"people": people}));
    assert!(!refused(&json!({"rules": {"deployed": true}})).is_empty());
    assert!(!refused(&json!({"rules": {"done": "yes"}})).is_empty());
    assert!(!refused(&json!({"surprise": 1})).is_empty());
    assert!(
        !refused(&json!({"repos": {"acme-example/app": {"rules": {"done": null, "x": 1}}}}))
            .is_empty()
    );
}
