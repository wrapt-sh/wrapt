//! REST DTOs: strict inputs, the pill mapping and event payload round trips.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use wrapt_core::Timestamp;
use wrapt_threads_api::{
    BucketProvider, CreateThread, CredentialType, RunnerLinkDirection, RunnerLinkState,
    RunnerLinkStatus, RunnerLinkUpdate, RunnerPairingState, RunnerPairingSummary, ThreadAgent,
    ThreadHandedOverV1, ThreadPatch, ThreadPill, ThreadStatus, ThreadStatusChangedV1,
    WaitingReason,
};

#[test]
fn opencode_and_its_api_key_accounts_have_stable_wire_strings() {
    // ADR-0118 OS5c-1: closed values today, carried into the registries by OS5b.
    let agents: Vec<_> = ThreadAgent::ALL.iter().map(|a| a.as_str()).collect();
    assert_eq!(agents, ["claude", "codex", "opencode"]);
    let providers: Vec<_> = BucketProvider::ALL.iter().map(|p| p.as_str()).collect();
    assert_eq!(
        providers,
        ["anthropic", "openai", "anthropic_api", "openai_api"]
    );
    let types: Vec<_> = CredentialType::ALL.iter().map(|t| t.as_str()).collect();
    assert_eq!(
        types,
        [
            "claude_oauth_token",
            "codex_auth_json",
            "anthropic_api_key",
            "openai_api_key"
        ]
    );
    assert_eq!(
        serde_json::to_value(ThreadAgent::Opencode).unwrap(),
        json!("opencode")
    );
    assert_eq!(
        serde_json::from_value::<CredentialType>(json!("openai_api_key")).unwrap(),
        CredentialType::OpenaiApiKey
    );
}

#[test]
fn every_status_has_the_pill_of_the_prd() {
    let pills: Vec<_> = ThreadStatus::ALL
        .iter()
        .map(|s| s.pill(None, 0).as_str())
        .collect();
    assert_eq!(
        pills,
        [
            "queued",
            "starting",
            "idle",
            "running",
            "suspended",
            "starting",
            "done",
            "failed"
        ]
    );
}

#[test]
fn the_pill_rule_covers_every_status_reason_and_pending_count() {
    use ThreadPill as P;
    use ThreadStatus as S;
    use WaitingReason as W;
    // idle: only a timed-out approval waits for the person.
    assert_eq!(S::Idle.pill(Some(W::Approval), 0), P::WaitingForYou);
    assert_eq!(S::Idle.pill(Some(W::Reply), 0), P::Idle);
    assert_eq!(S::Idle.pill(Some(W::Capacity), 0), P::Idle);
    assert_eq!(S::Idle.pill(None, 0), P::Idle);
    // running with `capacity` is still running.
    assert_eq!(S::Running.pill(Some(W::Capacity), 0), P::Running);
    assert_eq!(S::Running.pill(None, 0), P::Running);
    // a pending approval makes every live status wait for the person.
    for s in S::ALL {
        let expected = if s.is_terminal() {
            s.pill(None, 0)
        } else {
            P::WaitingForYou
        };
        assert_eq!(s.pill(None, 2), expected, "{s:?}");
        assert_eq!(s.pill(Some(W::Capacity), 1), expected, "{s:?}");
    }
    // a terminal status ignores pending approvals.
    assert_eq!(S::Done.pill(None, 3), P::Done);
    assert_eq!(S::Failed.pill(None, 3), P::Failed);
}

#[test]
fn inputs_refuse_unknown_members() {
    assert!(serde_json::from_value::<CreateThread>(json!({"goal": "x", "bogus": 1})).is_err());
    assert!(serde_json::from_value::<ThreadPatch>(json!({"title": "x", "owner_id": "x"})).is_err());
    // The data sources and the open-web toggle are gone (threads-ux-v2 D1): an old client that
    // still sends them gets a 400 instead of a silently ignored switch.
    assert!(
        serde_json::from_value::<CreateThread>(json!({"goal": "x", "sources": ["tasks"]})).is_err()
    );
    // A repo choice or a group parses, so the service can answer 422 at its pointer (ADR-0112: a
    // thread checks out every repo of its project); neither is ever written back.
    for refused in [
        json!({"goal": "x", "repos": [{"repo": "acme/app"}]}),
        json!({"goal": "x", "repo_group": "web"}),
    ] {
        let parsed: CreateThread = serde_json::from_value(refused).unwrap();
        assert!(parsed.repos.is_some() || parsed.repo_group.is_some());
        let back = serde_json::to_value(&parsed).unwrap();
        assert!(back.get("repos").is_none() && back.get("repo_group").is_none());
    }
    for bogus in [
        json!({"sources": {"revenue": true}}),
        json!({"open_web": true}),
    ] {
        assert!(serde_json::from_value::<ThreadPatch>(bogus).is_err());
    }
    let create: CreateThread = serde_json::from_value(json!({"goal": "Fix it"})).unwrap();
    assert_eq!(create.goal.as_deref(), Some("Fix it"));
    assert!(create.project.is_none() && create.branch.is_none() && !create.private);
}

#[test]
fn payloads_round_trip() {
    let changed = ThreadStatusChangedV1 {
        from: ThreadStatus::Queued,
        to: ThreadStatus::Provisioning,
        waiting_reason: None,
        failure_class: None,
    };
    let value = serde_json::to_value(&changed).unwrap();
    assert_eq!(value["from"], "queued");
    assert_eq!(
        serde_json::from_value::<ThreadStatusChangedV1>(value).unwrap(),
        changed
    );
    let handed = json!({
        "handover_id": "0192a000-0000-7000-8000-000000000001",
        "from_user": "0192a000-0000-7000-8000-000000000002",
        "to_user": "0192a000-0000-7000-8000-000000000003"
    });
    assert!(serde_json::from_value::<ThreadHandedOverV1>(handed).is_ok());
}

fn summary(link: Option<RunnerLinkStatus>) -> RunnerPairingSummary {
    RunnerPairingSummary {
        id: "0192a000-0000-7000-8000-000000000001".parse().unwrap(),
        state: RunnerPairingState::Confirmed,
        fingerprint: "SHA256:abc".to_owned(),
        hostname: "build-1.example".to_owned(),
        confirmed_at: None,
        link,
    }
}

fn keys(value: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

/// OV4c T11: the pairing summary carries a `link` object only when the pairing has a link.
#[test]
fn the_link_object_is_absent_without_a_link_and_exact_with_one() {
    let plain = serde_json::to_value(summary(None)).unwrap();
    assert_eq!(
        keys(&plain),
        ["confirmed_at", "fingerprint", "hostname", "id", "state"]
    );

    let changed_at = Timestamp::from_microsecond(1_764_000_000_000_000).unwrap();
    let dialed = serde_json::to_value(summary(Some(RunnerLinkStatus {
        direction: RunnerLinkDirection::WraptDials,
        state: RunnerLinkState::VersionRefused,
        changed_at,
        address: Some("192.0.2.10:8097".to_owned()),
        update: Some(RunnerLinkUpdate::Runner),
    })))
    .unwrap();
    let link = &dialed["link"];
    assert_eq!(
        keys(link),
        ["address", "changed_at", "direction", "state", "update"]
    );
    assert_eq!(link["direction"], "wrapt_dials");
    assert_eq!(link["state"], "version_refused");
    assert_eq!(link["update"], "runner");
    assert_eq!(link["address"], "192.0.2.10:8097");

    // A runner that dials has no address; without a refusal there is no `update`.
    let dials_in = serde_json::to_value(summary(Some(RunnerLinkStatus {
        direction: RunnerLinkDirection::RunnerDials,
        state: RunnerLinkState::Connected,
        changed_at,
        address: None,
        update: None,
    })))
    .unwrap();
    assert_eq!(
        keys(&dials_in["link"]),
        ["changed_at", "direction", "state"]
    );
    for (state, text) in [
        (RunnerLinkState::Waiting, "waiting"),
        (RunnerLinkState::KeyRefused, "key_refused"),
        (RunnerLinkState::Unreachable, "unreachable"),
        (RunnerLinkState::UnknownToMachine, "unknown_to_machine"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), text);
    }
}
