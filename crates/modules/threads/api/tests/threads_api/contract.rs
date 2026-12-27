//! Wire-form tests: the ADR-0052 example, every internal DTO pinned by a snapshot, the client
//! token rule, error codes and the redaction of seat secrets.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::str::FromStr;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::{ErrorCode, HasErrorCode, Timestamp};
use wrapt_threads_api::events::v1::{self, Event, EventData, EventKind};
use wrapt_threads_api::internal::{
    self, AgentCredential, AssignedSeq, BindingOwner, BindingSeat, BindingSource, ClientToken,
    ClientTokenError, CommandsResponse, DriverCommand, DriverCommandAck, DriverCommandBody,
    DriverCommandsResponse, EventBatch, EventBatchAck, GithubCredential, InternalErrorCode,
    InternalProblem, LimitAck, LimitReport, LimitSignal, MachineInfo, MachineLimits, NewEvent,
    RepoConfig, RepoConfigAck, RepoConfigEntry, RepoSpec, ReportError, ReportErrorClass,
    SandboxCommand, SandboxCredentials, SeatDelivery, SeatSecret, StateAck, StateReport, StepAck,
    StepItem, StepReport, ThreadBinding, Transition, WriteBack, WriteBackAck,
};
use wrapt_threads_api::{
    AllowedFor, AllowedMode, ApprovalDecision, ApprovalId, ApprovalKind, Autonomy, CommandOutcome,
    CredentialId, CredentialType, DataSource, DriverMode, EventOrigin, ImageChannel, LeaseId,
    SandboxDesiredState, SandboxSize, SandboxState, StepState, ThreadAgent, ThreadKind,
    ThreadStatus, ThreadsError,
};

fn ts(s: &str) -> Timestamp {
    serde_json::from_value(json!(s)).unwrap()
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x0190_a1b2_0000_7000_8000_0000_0000_0000 + n)
}

fn roundtrip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) -> Value {
    let json = serde_json::to_value(value).unwrap();
    let back: T = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(&back, value, "serde round trip");
    json
}

// ---- events v1 -----------------------------------------------------------------------------

/// The example of ADR-0052 section 7, with a `blob:` reference for the output (plan D5 records
/// the deviation from S3). Must survive a round trip unchanged.
#[test]
fn the_adr_0052_example_round_trips_unchanged() {
    let golden = json!({
        "v": 1, "thread": "TH-1", "seq": 1042, "at": "2026-10-20T13:06:11.204Z",
        "turn": "tu_01JB", "origin": "chat", "kind": "tool.completed",
        "data": { "call_id": "c_17", "status": "ok", "summary": "ok · 13 passed",
                  "exit_code": 0, "output_ref": "blob:0190a1b2-0000-7000-8000-000000000001" }
    });
    let event: Event = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(event.v, v1::VERSION);
    assert_eq!(event.seq, 1042);
    assert_eq!(event.kind, EventKind::ToolCompleted);
    assert_eq!(event.origin, EventOrigin::Chat);
    assert_eq!(serde_json::to_value(&event).unwrap(), golden);
    match event.data().unwrap() {
        EventData::ToolCompleted(d) => {
            assert_eq!(d.call_id, "c_17");
            assert_eq!(d.exit_code, Some(0));
            assert_eq!(d.summary.as_deref(), Some("ok · 13 passed"));
            assert!(d.output_ref.unwrap().starts_with("blob:"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_unknown_kind_round_trips_its_raw_json() {
    let raw = json!({
        "v": 1, "thread": "TH-1", "seq": 7, "at": "2026-10-20T13:06:11.204Z",
        "origin": "system", "kind": "future.thing",
        "data": { "anything": [1, 2, { "nested": true }], "x": null }
    });
    let event: Event = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(event.kind, EventKind::Unknown("future.thing".into()));
    assert!(!event.kind.is_delta());
    assert_eq!(serde_json::to_value(&event).unwrap(), raw);
    assert!(matches!(
        event.data().unwrap(),
        EventData::Unknown { ref kind, .. } if kind == "future.thing"
    ));
}

#[test]
fn only_the_deltas_and_the_state_reports_are_not_persisted() {
    let deltas: Vec<_> = EventKind::KNOWN.iter().filter(|k| k.is_delta()).collect();
    assert_eq!(
        deltas,
        vec![&EventKind::MessageAgentDelta, &EventKind::ToolOutputDelta]
    );
    for k in EventKind::KNOWN {
        assert_eq!(EventKind::from_wire(k.as_str()), *k);
        assert_eq!(
            k.is_persisted(),
            !k.is_delta() && !matches!(k, EventKind::GitStatus | EventKind::ContextReport)
        );
    }
    assert!(!EventKind::GitStatus.is_delta());
    assert!(!EventKind::ContextReport.is_delta());
    assert_eq!(EventKind::KNOWN.len(), 17);
}

#[test]
fn every_known_kind_decodes_its_typed_payload() {
    let samples: Vec<(EventKind, Value)> = vec![
        (EventKind::TurnStarted, json!({})),
        (
            EventKind::TurnCompleted,
            json!({"status": "failed", "error": "Agent process restarted"}),
        ),
        (
            EventKind::MessageUser,
            json!({"text": "hi", "attachments": [{"name": "a.png"}]}),
        ),
        (
            EventKind::MessageAgentDelta,
            json!({"msg_id": "m1", "text": "he"}),
        ),
        (
            EventKind::MessageAgent,
            json!({"msg_id": "m1", "text": "hello"}),
        ),
        (EventKind::Reasoning, json!({"summary": "thinking"})),
        (
            EventKind::ToolStarted,
            json!({"call_id": "c1", "family": "mcp", "name": "search", "server": "harness", "module": "meetings", "input": {"q": "x"}}),
        ),
        (
            EventKind::ToolCompleted,
            json!({"call_id": "c1", "status": "error"}),
        ),
        (
            EventKind::ToolOutputDelta,
            json!({"call_id": "c1", "chunk": "ok\n"}),
        ),
        (
            EventKind::FileChanged,
            json!({"path": "src/a.rs", "change": "modified", "additions": 3, "deletions": 1}),
        ),
        (
            EventKind::PlanUpdated,
            json!({"items": [{"text": "write", "status": "in_progress"}]}),
        ),
        (
            EventKind::ApprovalRequested,
            json!({"approval_id": id(1), "kind": "tool", "details": {"tool": "Bash"}}),
        ),
        (
            EventKind::ApprovalResolved,
            json!({"approval_id": id(1), "decision": "allow_once"}),
        ),
        (
            EventKind::Usage,
            json!({"model": "claude-sonnet-5-5", "input": 10, "cache_read": 5, "cache_write": 2, "output": 7}),
        ),
        (
            EventKind::System,
            json!({"code": "setup.failed", "text": "Repo setup failed"}),
        ),
        (
            EventKind::ContextReport,
            json!({"used": 120_000, "window": 1_000_000}),
        ),
        (
            EventKind::GitStatus,
            json!({"repos": [{"repo": "acme/app", "branch": null, "ahead": 0, "files_changed": 1,
                "additions": 2, "deletions": 0, "more": 0,
                "files": [{"path": "src/a.rs", "additions": 2, "deletions": 0, "status": "added"}]}]}),
        ),
    ];
    assert_eq!(samples.len(), EventKind::KNOWN.len());
    for (kind, data) in samples {
        let decoded = EventData::decode(&kind, &data).unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert!(!matches!(decoded, EventData::Unknown { .. }), "{kind}");
    }
    // A known kind with a payload of the wrong shape is an error, not silently opaque.
    assert!(EventData::decode(&EventKind::Usage, &json!({"input": "many"})).is_err());
    // Fields added later are ignored.
    assert!(
        EventData::decode(
            &EventKind::System,
            &json!({"code": "c", "text": "t", "new": 1})
        )
        .is_ok()
    );
}

// ---- internal API snapshots ----------------------------------------------------------------

fn machine() -> MachineInfo {
    MachineInfo {
        id: "harness-m-th-12-g1-claim-a1".into(),
        address: Some("172.30.4.9".parse().unwrap()),
        image: Some("wrapt-thread:wrapt-2026.10.18".into()),
        limits: Some(MachineLimits {
            cpus: 4,
            memory_mib: 16384,
        }),
        zone: Some("local".into()),
        started_at: Some(ts("2026-10-25T09:00:00Z")),
        wrapt: Some(wrapt_threads_api::WraptInfo {
            skills: vec!["wrapt-company".into(), "acme".into()],
            tools: vec!["harness".into(), "gh".into()],
        }),
        capabilities: Vec::new(),
    }
}

fn repos() -> Vec<RepoSpec> {
    vec![RepoSpec {
        repo: "wrapt-example/shop".into(),
        branch: "t-205/fix-checkout".into(),
        base_branch: "main".into(),
        created_branch: true,
        start_from: None,
    }]
}

#[allow(deprecated)] // the legacy binding fields stay until the contract step (plan D4)
fn binding() -> ThreadBinding {
    ThreadBinding {
        schema: 1,
        thread: "TH-12".into(),
        thread_id: Some(id(0xaa)),
        sandbox: "th-12".into(),
        generation: 3,
        resume: false,
        owner: BindingOwner {
            id: id(10),
            handle: "maya".into(),
            display_name: "Maya Example".into(),
            git_email: "maya@wrapt.example".into(),
        },
        agent: ThreadAgent::Claude,
        model: "claude-opus-5-5".into(),
        effort: None,
        fast: false,
        autonomy: Autonomy::Autonomous,
        driver: DriverMode::None,
        session_id: Some(id(11).to_string()),
        size: SandboxSize::S4x16,
        image_channel: ImageChannel::Stable,
        kind: ThreadKind::Interactive,
        skills: Vec::new(),
        library_skills: Vec::new(),
        harnesses: Vec::new(),
        data_sources: vec![
            BindingSource {
                source: DataSource::Tasks,
                enabled: true,
            },
            BindingSource {
                source: DataSource::Revenue,
                enabled: false,
            },
        ],
        open_web: false,
        repos: repos(),
        context_md: "# Goal\nFix checkout\n".into(),
        account: None,
        seat: Some(BindingSeat {
            lease_id: LeaseId::from_uuid(id(12)),
            fence: 41,
            credential_type: CredentialType::ClaudeOauthToken,
        }),
    }
}

#[test]
fn thread_binding_snapshot_and_no_secret_field() {
    let json = roundtrip(&binding());
    insta::assert_json_snapshot!("thread_binding", json);
    // The binding is a plain file in the VM: no key of it may name a secret.
    fn keys(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, v) in m {
                    out.push(k.to_lowercase());
                    keys(v, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|v| keys(v, out)),
            _ => {}
        }
    }
    let mut all = Vec::new();
    keys(&json, &mut all);
    for key in &all {
        for word in [
            "secret",
            "token",
            "password",
            "ciphertext",
            "api_key",
            "auth_json",
            "bearer",
        ] {
            assert!(!key.contains(word), "binding key {key} mentions {word}");
        }
    }
}

#[test]
fn loop_run_binding_snapshot_and_older_documents_default() {
    let mut b = binding();
    b.kind = ThreadKind::LoopRun;
    b.skills = vec!["triage".into(), "weekly-digest".into()];
    insta::assert_json_snapshot!("thread_binding_loop_run", roundtrip(&b));
    // A document written before `kind` and `skills` existed still reads: an interactive thread
    // without skills (AG6d, additive fields).
    let mut old = serde_json::to_value(binding()).unwrap();
    let map = old.as_object_mut().unwrap();
    map.remove("kind");
    map.remove("skills");
    // And one written before `thread_id` (2026-12-19).
    map.remove("thread_id");
    let read: ThreadBinding = serde_json::from_value(old).unwrap();
    assert_eq!(read.kind, ThreadKind::Interactive);
    assert!(read.skills.is_empty());
    assert_eq!(read.thread_id, None);
}

#[test]
fn commands_snapshot() {
    let command = SandboxCommand {
        runner: None,
        instance_members: None,
        sandbox: "th-12".into(),
        thread: "TH-12".into(),
        generation: 3,
        desired: SandboxDesiredState::Running,
        state: SandboxState::Pending,
        attempt: 0,
        size: SandboxSize::S4x16,
        image_channel: ImageChannel::Stable,
        workspace_ref: None,
        snapshot_ref: None,
        machine: None,
        repos: repos(),
        binding: Some(binding()),
    };
    let suspended = SandboxCommand {
        runner: None,
        instance_members: None,
        desired: SandboxDesiredState::Suspended,
        state: SandboxState::Ready,
        generation: 4,
        attempt: 0,
        workspace_ref: Some("harness-ws-th-12-g1".into()),
        machine: Some(machine()),
        binding: None,
        ..command.clone()
    };
    let response = CommandsResponse {
        epochs: Default::default(),
        retired: Vec::new(),
        commands: vec![command, suspended],
        cursor: "c-0042".into(),
    };
    let json = roundtrip(&response);
    insta::assert_json_snapshot!("commands_response", json);
}

#[test]
fn commands_query_wait_is_capped() {
    use internal::CommandsQuery;
    let q = |w: Option<&str>| CommandsQuery {
        runner: None,
        owner: None,
        wait: w.map(str::to_owned),
        after: None,
    };
    assert_eq!(q(Some("20s")).wait_seconds(), 20);
    assert_eq!(q(Some("5")).wait_seconds(), 5);
    assert_eq!(q(Some("600s")).wait_seconds(), internal::MAX_WAIT_SECONDS);
    assert_eq!(q(Some("soon")).wait_seconds(), 0);
    assert_eq!(q(None).wait_seconds(), 0);
}

#[test]
fn state_report_and_ack_snapshots() {
    let ready = StateReport {
        epoch: None,
        runner_user: None,
        generation: 3,
        transition: Transition::Attach,
        attempt: 1,
        state: SandboxState::Ready,
        machine: Some(machine()),
        workspace_ref: Some("harness-ws-th-12-g1".into()),
        snapshot_ref: None,
        dirty: Some(false),
        error: None,
        unsupported: None,
    };
    let failed = StateReport {
        epoch: None,
        runner_user: None,
        generation: 3,
        transition: Transition::Claim,
        attempt: 2,
        state: SandboxState::Failed,
        machine: None,
        workspace_ref: None,
        snapshot_ref: None,
        dirty: None,
        error: Some(ReportError {
            class: ReportErrorClass::Capacity,
            retryable: true,
            detail: "no free machine".into(),
        }),
        unsupported: None,
    };
    insta::assert_json_snapshot!("state_report_ready", roundtrip(&ready));
    insta::assert_json_snapshot!("state_report_failed", roundtrip(&failed));
    insta::assert_json_snapshot!(
        "state_ack",
        roundtrip(&StateAck {
            generation: 3,
            desired: SandboxDesiredState::Running,
            duplicate: false
        })
    );
}

#[test]
fn report_error_classes_map_to_failure_classes() {
    use wrapt_threads_api::FailureClass as F;
    assert_eq!(ReportErrorClass::Boot.failure_class(), Some(F::Boot));
    assert_eq!(
        ReportErrorClass::RepoAccess.failure_class(),
        Some(F::RepoAccess)
    );
    assert_eq!(
        ReportErrorClass::DriverFailed.failure_class(),
        Some(F::DriverFailed)
    );
    assert_eq!(ReportErrorClass::Timeout.failure_class(), Some(F::Timeout));
    assert_eq!(ReportErrorClass::Capacity.failure_class(), None);
    assert_eq!(ReportErrorClass::Provider.failure_class(), None);
}

#[test]
fn step_report_snapshot() {
    let report = StepReport {
        epoch: None,
        generation: 3,
        steps: vec![
            StepItem {
                key: internal::step_keys::START_VM.into(),
                state: StepState::Done,
                started_at: Some(ts("2026-10-25T09:00:01Z")),
                finished_at: Some(ts("2026-10-25T09:00:09Z")),
                detail: None,
            },
            StepItem {
                key: internal::step_keys::RUN_REPO_SETUP.into(),
                state: StepState::Failed,
                started_at: Some(ts("2026-10-25T09:00:12Z")),
                finished_at: Some(ts("2026-10-25T09:00:30Z")),
                detail: Some("setup exited with 1".into()),
            },
        ],
    };
    insta::assert_json_snapshot!("step_report", roundtrip(&report));
    insta::assert_json_snapshot!("step_ack", roundtrip(&StepAck { recorded: 2 }));
    assert_eq!(internal::step_keys::ALL.len(), 7);
}

#[test]
fn repo_config_snapshot() {
    let config = RepoConfig {
        generation: 3,
        repos: vec![RepoConfigEntry {
            repo: "wrapt-example/shop".into(),
            egress: vec!["registry.example".into(), "*.cdn.example".into()],
            harness_opt_in: [("acme-harness".to_owned(), true)].into(),
        }],
    };
    insta::assert_json_snapshot!("repo_config", roundtrip(&config));
    insta::assert_json_snapshot!("repo_config_ack", roundtrip(&RepoConfigAck { updated: 1 }));
}

#[test]
fn seat_delivery_and_write_back_snapshots_and_redaction() {
    let delivery = SeatDelivery {
        lease_id: LeaseId::from_uuid(id(12)),
        fence: 41,
        credential_id: CredentialId::from_uuid(id(13)),
        credential_type: CredentialType::CodexAuthJson,
        secret: SeatSecret::new("fictional-secret-value"),
        login_revision: 2,
    };
    let json = serde_json::to_value(&delivery).unwrap();
    insta::assert_json_snapshot!("seat_delivery", json);
    let back: SeatDelivery = serde_json::from_value(json).unwrap();
    assert_eq!(back.secret.expose(), "fictional-secret-value");
    // Debug never shows the secret, for the secret, the delivery and the write-back.
    assert!(!format!("{delivery:?}").contains("fictional-secret-value"));
    let write_back = WriteBack {
        sandbox: "th-12".into(),
        generation: 3,
        fence: 41,
        content: SeatSecret::new("{\"tokens\":\"fictional-refresh\"}"),
        login_revision: Some(2),
    };
    assert!(!format!("{write_back:?}").contains("fictional-refresh"));
    insta::assert_json_snapshot!("write_back", serde_json::to_value(&write_back).unwrap());
    insta::assert_json_snapshot!(
        "write_back_ack",
        roundtrip(&WriteBackAck {
            credential_id: CredentialId::from_uuid(id(13)),
            stored: true
        })
    );
}

/// ADR-0054 (2026-12-09): the login revision is additive in both directions.
#[test]
fn the_login_revision_is_additive_in_the_delivery_and_the_write_back() {
    let older_core = json!({
        "lease_id": "0190a1b2-0000-7000-8000-00000000000c",
        "fence": 41,
        "credential_id": "0190a1b2-0000-7000-8000-00000000000d",
        "credential_type": "codex_auth_json",
        "secret": "fictional-secret-value"
    });
    let delivery: SeatDelivery = serde_json::from_value(older_core).unwrap();
    assert_eq!(delivery.login_revision, 0);
    let older_guest = json!({"sandbox": "th-12", "generation": 3, "fence": 41, "content": "{}"});
    let write_back: WriteBack = serde_json::from_value(older_guest).unwrap();
    assert_eq!(write_back.login_revision, None);
    let wire = serde_json::to_value(&write_back).unwrap();
    assert!(wire.get("login_revision").is_none(), "{wire}");
}

#[test]
fn sandbox_credentials_snapshot_and_redaction() {
    let creds = SandboxCredentials {
        agent: AgentCredential {
            grant_id: "gr_fictional_1".to_owned(),
            token: SeatSecret::new("hrn_agt_fictional-agent-token"),
            expires_at: ts("2026-10-25T12:30:00Z"),
            refresh_after: ts("2026-10-25T12:15:00Z"),
        },
        github: Some(GithubCredential {
            token: SeatSecret::new("ghs_fictional-installation-token"),
            expires_at: ts("2026-10-25T13:00:00Z"),
            refresh_after: ts("2026-10-25T12:30:00Z"),
            repositories: vec!["acme/app".to_owned()],
        }),
        github_denied: vec!["acme/private".to_owned()],
        github_public_read_only: Vec::new(),
        credentials: [(
            "acme-harness.acme".to_owned(),
            internal::DeliveredCredential {
                provider: "acme".to_owned(),
                token: SeatSecret::new("fictional-acme-token"),
                base_url: "https://acme.example".to_owned(),
                env: [
                    ("ACME_API_TOKEN".to_owned(), "token".to_owned()),
                    ("ACME_API_URL".to_owned(), "base_url".to_owned()),
                ]
                .into(),
            },
        )]
        .into(),
    };
    let json = serde_json::to_value(&creds).unwrap();
    insta::assert_json_snapshot!("sandbox_credentials", json);
    let back: SandboxCredentials = serde_json::from_value(json).unwrap();
    assert_eq!(back.agent.token.expose(), "hrn_agt_fictional-agent-token");
    let acme = &back.credentials["acme-harness.acme"];
    assert_eq!(acme.token.expose(), "fictional-acme-token");
    assert_eq!(acme.base_url, "https://acme.example");
    // Debug shows neither token.
    let debug = format!("{creds:?}");
    assert!(!debug.contains("fictional-agent-token") && !debug.contains("fictional-acme"));
    assert!(!debug.contains("ghs_fictional"));
    let github = back.github.unwrap();
    assert_eq!(github.token.expose(), "ghs_fictional-installation-token");
    assert_eq!(github.repositories, ["acme/app"]);
    assert_eq!(back.github_denied, ["acme/private"]);
    // Without a harness credential the map is omitted.
    let plain = SandboxCredentials {
        credentials: Default::default(),
        ..creds
    };
    let wire = serde_json::to_value(&plain).unwrap();
    assert!(wire.get("credentials").is_none());
    // An older core's answer (no `github` keys) still parses.
    let mut old = serde_json::to_value(&plain).unwrap();
    old.as_object_mut().unwrap().remove("github");
    old.as_object_mut().unwrap().remove("github_denied");
    let old: SandboxCredentials = serde_json::from_value(old).unwrap();
    assert!(old.github.is_none() && old.github_denied.is_empty());
    let plain = SandboxCredentials {
        github: None,
        ..plain
    };
    assert_eq!(serde_json::to_value(&plain).unwrap()["github"], Value::Null);
}

#[test]
fn github_public_read_only_is_additive_on_the_wire() {
    let creds = SandboxCredentials {
        agent: AgentCredential {
            grant_id: "gr_fictional_1".to_owned(),
            token: SeatSecret::new("hrn_agt_fictional-agent-token"),
            expires_at: ts("2026-10-25T12:30:00Z"),
            refresh_after: ts("2026-10-25T12:15:00Z"),
        },
        github: None,
        github_denied: Vec::new(),
        github_public_read_only: vec!["acme/open".to_owned()],
        credentials: Default::default(),
    };
    // Present when non-empty, and it round trips.
    let json = serde_json::to_value(&creds).unwrap();
    assert_eq!(
        json["github_public_read_only"],
        serde_json::json!(["acme/open"])
    );
    let back: SandboxCredentials = serde_json::from_value(json).unwrap();
    assert_eq!(back.github_public_read_only, ["acme/open"]);
    // Omitted when empty: the previous wire is unchanged.
    let plain = SandboxCredentials {
        github_public_read_only: Vec::new(),
        ..creds
    };
    let json = serde_json::to_value(&plain).unwrap();
    assert!(json.get("github_public_read_only").is_none());
    // An older core's answer (no key) parses as empty.
    let old: SandboxCredentials = serde_json::from_value(json).unwrap();
    assert!(old.github_public_read_only.is_empty());
}

#[test]
fn the_generic_credentials_and_opt_in_are_additive_on_the_wire() {
    use std::collections::BTreeMap;
    let delivered = internal::DeliveredCredential {
        provider: "acme".to_owned(),
        token: SeatSecret::new("fictional-acme-token"),
        base_url: "https://acme.example".to_owned(),
        env: BTreeMap::from([("ACME_API_TOKEN".to_owned(), "token".to_owned())]),
    };
    let creds = SandboxCredentials {
        agent: AgentCredential {
            grant_id: "gr_fictional_1".to_owned(),
            token: SeatSecret::new("hrn_agt_fictional-agent-token"),
            expires_at: ts("2026-10-25T12:30:00Z"),
            refresh_after: ts("2026-10-25T12:15:00Z"),
        },
        github: None,
        github_denied: Vec::new(),
        github_public_read_only: Vec::new(),
        credentials: BTreeMap::from([("acme-harness.acme-key".to_owned(), delivered)]),
    };
    let json = serde_json::to_value(&creds).unwrap();
    assert_eq!(
        json["credentials"]["acme-harness.acme-key"]["env"]["ACME_API_TOKEN"],
        "token"
    );
    let back: SandboxCredentials = serde_json::from_value(json).unwrap();
    assert_eq!(
        back.credentials["acme-harness.acme-key"].token.expose(),
        "fictional-acme-token"
    );
    assert!(!format!("{creds:?}").contains("fictional-acme-token"));
    // The repository opt-in is omitted when empty and parses when absent.
    let entry = RepoConfigEntry {
        repo: "wrapt-example/shop".into(),
        egress: vec![],
        harness_opt_in: BTreeMap::from([("acme".to_owned(), true)]),
    };
    let json = serde_json::to_value(&entry).unwrap();
    assert_eq!(json["harness_opt_in"]["acme"], true);
    let mut old = json;
    old.as_object_mut().unwrap().remove("harness_opt_in");
    let old: RepoConfigEntry = serde_json::from_value(old).unwrap();
    assert!(old.harness_opt_in.is_empty());
}

#[test]
fn event_batch_snapshots() {
    let batch = EventBatch {
        epoch: None,
        generation: 3,
        events: vec![
            NewEvent {
                parent: None,
                event_id: id(20),
                at: ts("2026-10-25T09:05:00.123Z"),
                turn: Some("tu_01".into()),
                origin: EventOrigin::Chat,
                kind: EventKind::MessageAgent,
                data: json!({"msg_id": "m1", "text": "Done."}),
            },
            NewEvent {
                parent: None,
                event_id: id(21),
                at: ts("2026-10-25T09:05:00.200Z"),
                turn: None,
                origin: EventOrigin::System,
                kind: EventKind::Unknown("future.thing".into()),
                data: json!({"k": 1}),
            },
        ],
    };
    insta::assert_json_snapshot!("event_batch", roundtrip(&batch));
    let ack = EventBatchAck {
        assigned: vec![
            AssignedSeq {
                event_id: id(20),
                seq: Some(1042),
            },
            AssignedSeq {
                event_id: id(22),
                seq: None,
            },
        ],
        stale: false,
    };
    insta::assert_json_snapshot!("event_batch_ack", roundtrip(&ack));
}

#[test]
fn driver_commands_snapshots_for_every_kind() {
    let bodies = vec![
        DriverCommandBody::Send {
            text: "run the tests".into(),
            refs: vec!["T-205".into()],
            attachments: vec![],
            interrupt: false,
            plan: false,
        },
        DriverCommandBody::Interrupt,
        DriverCommandBody::Approve {
            approval_id: ApprovalId::from_uuid(id(30)),
            decision: ApprovalDecision::AllowThread,
            message: Some("go ahead".into()),
        },
        DriverCommandBody::SwitchDriver {
            to: DriverMode::Console,
            interrupt: true,
        },
        DriverCommandBody::SetPermissionMode {
            mode: Autonomy::Ask,
        },
        DriverCommandBody::RestartDriver {
            reason: "seat_rotated".into(),
        },
        DriverCommandBody::ScrubCredentials,
        DriverCommandBody::Stop,
    ];
    let kinds: Vec<_> = bodies.iter().map(|b| b.kind().as_str()).collect();
    assert_eq!(
        kinds,
        [
            "send",
            "interrupt",
            "approve",
            "switch_driver",
            "set_permission_mode",
            "restart_driver",
            "scrub_credentials",
            "stop"
        ]
    );
    let commands: Vec<DriverCommand> = bodies
        .into_iter()
        .enumerate()
        .map(|(i, body)| DriverCommand {
            seq: i as u64 + 1,
            generation: 3,
            body,
        })
        .collect();
    for c in &commands {
        // the `kind` tag of the flattened body equals the stored kind
        let json = roundtrip(c);
        assert_eq!(json["kind"], c.body.kind().as_str());
    }
    insta::assert_json_snapshot!(
        "driver_commands",
        roundtrip(&DriverCommandsResponse { commands })
    );
    insta::assert_json_snapshot!(
        "driver_command_ack",
        roundtrip(&DriverCommandAck {
            generation: 3,
            outcome: CommandOutcome::Ok,
            detail: None
        })
    );
}

#[test]
fn a_send_command_defaults_missing_fields() {
    let c: DriverCommand =
        serde_json::from_value(json!({"seq": 1, "generation": 2, "kind": "send", "text": "hi"}))
            .unwrap();
    assert_eq!(
        c.body,
        DriverCommandBody::Send {
            text: "hi".into(),
            refs: vec![],
            attachments: vec![],
            interrupt: false,
            plan: false,
        }
    );
}

#[test]
fn limit_report_snapshots() {
    let hit = LimitReport {
        generation: 3,
        lease_fence: 41,
        signal: LimitSignal::LimitHit,
        resets_at: Some(ts("2026-10-25T14:00:00Z")),
        five_hour_pct: None,
        weekly_pct: None,
    };
    let window = LimitReport {
        generation: 3,
        lease_fence: 41,
        signal: LimitSignal::WindowReport,
        resets_at: None,
        five_hour_pct: Some(62.5),
        weekly_pct: Some(18.0),
    };
    insta::assert_json_snapshot!("limit_report_hit", roundtrip(&hit));
    insta::assert_json_snapshot!("limit_report_window", roundtrip(&window));
    insta::assert_json_snapshot!(
        "limit_ack",
        roundtrip(&LimitAck {
            cooling: true,
            rotated: false,
            waiting_until: Some(ts("2026-10-25T14:00:00Z"))
        })
    );
}

// ---- tokens, paths, errors -----------------------------------------------------------------

#[test]
fn session_archive_contract_snapshots_and_redaction() {
    use internal::{
        SessionArchive, SessionArchivePart, SessionArchivePartAck, SessionArchiveQuery,
    };
    let upload = SessionArchivePart {
        generation: 7,
        archive_id: Uuid::from_u128(0x0190a1b2000070008000000000000001),
        part: 0,
        parts: 1,
        agent: ThreadAgent::Claude,
        session_id: "fictional-session".into(),
        path: "projects/-data-workspace/fictional-session.jsonl".into(),
        sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
        content_b64: "H4sIAAAAAAAA/wMAAAAAAAAAAAA=".into(),
    };
    insta::assert_json_snapshot!("session_archive_part", roundtrip(&upload));
    let archive = SessionArchive {
        agent: upload.agent,
        session_id: upload.session_id.clone(),
        path: upload.path.clone(),
        sha256: upload.sha256.clone(),
        content_b64: upload.content_b64.clone(),
        created_at: ts("2026-10-26T12:00:00Z"),
    };
    insta::assert_json_snapshot!("session_archive", roundtrip(&archive));
    insta::assert_json_snapshot!(
        "session_archive_part_ack",
        roundtrip(&SessionArchivePartAck {
            complete: true,
            stored: true,
            sha256: upload.sha256.clone(),
        })
    );
    insta::assert_json_snapshot!(
        "session_archive_query",
        roundtrip(&SessionArchiveQuery {
            session_id: upload.session_id.clone(),
        })
    );
    for debug in [format!("{upload:?}"), format!("{archive:?}")] {
        assert!(!debug.contains(&upload.content_b64));
        assert!(!debug.contains(&upload.path));
        assert!(!debug.contains(&upload.session_id));
    }
}

#[test]
fn client_token_follows_the_provider_rule() {
    let t = ClientToken::for_transition("th-12", 3, Transition::Attach, 1).unwrap();
    assert_eq!(t.as_str(), "th-12-g3-attach-a1");
    let t = ClientToken::for_transition("th-12", 3, Transition::CreateWorkspace, 2).unwrap();
    assert_eq!(t.to_string(), "th-12-g3-create-workspace-a2");
    // The same inputs always give the same token; a new attempt gives a new one.
    let again = ClientToken::for_transition("th-12", 3, Transition::CreateWorkspace, 2).unwrap();
    assert_eq!(again, t);
    assert_ne!(
        ClientToken::for_transition("th-12", 3, Transition::CreateWorkspace, 3).unwrap(),
        t
    );
    // [a-z0-9][a-z0-9-]*, at most 64 characters, for every transition at realistic sizes.
    for tr in [
        Transition::Claim,
        Transition::CreateWorkspace,
        Transition::Attach,
        Transition::Detach,
        Transition::Snapshot,
        Transition::Terminate,
        Transition::DeleteWorkspace,
        Transition::DeleteSnapshot,
        Transition::Observe,
    ] {
        let t = ClientToken::for_transition(
            "th-999999999999",
            u64::from(u32::MAX),
            tr,
            u64::from(u32::MAX),
        )
        .unwrap();
        let s = t.as_str();
        assert!(s.len() <= 64, "{s}");
        assert!(s.chars().next().unwrap().is_ascii_alphanumeric());
        assert!(
            s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{s}"
        );
    }
    assert_eq!(
        ClientToken::for_transition("TH-12", 1, Transition::Claim, 1),
        Err(ClientTokenError::BadSandbox)
    );
    assert_eq!(
        ClientToken::for_transition("-th", 1, Transition::Claim, 1),
        Err(ClientTokenError::BadSandbox)
    );
    assert_eq!(
        ClientToken::for_transition(&"a".repeat(60), 1, Transition::Claim, 1),
        Err(ClientTokenError::TooLong)
    );
}

#[test]
fn paths_cover_every_route_of_the_plan() {
    use internal::paths;
    assert_eq!(paths::PREFIX, "/api/internal");
    assert_eq!(paths::COMMANDS, "/sandbox/commands");
    assert_eq!(paths::state("th-12"), "/sandbox/th-12/state");
    assert_eq!(paths::steps("th-12"), "/sandbox/th-12/steps");
    assert_eq!(paths::binding("th-12"), "/sandbox/th-12/binding");
    assert_eq!(paths::repo_config("th-12"), "/sandbox/th-12/repo-config");
    assert_eq!(paths::seat("th-12"), "/sandbox/th-12/seat");
    assert_eq!(paths::credentials("th-12"), "/sandbox/th-12/credentials");
    assert_eq!(
        paths::skill("th-12", "release-notes", 3),
        "/sandbox/th-12/skills/release-notes/3"
    );
    assert!(paths::ALL.contains(&paths::SKILL));
    assert_eq!(paths::write_back("c1"), "/sandbox/credentials/c1:writeBack");
    assert_eq!(paths::events("th-12"), "/sandbox/th-12/events");
    assert_eq!(
        paths::driver_commands("th-12"),
        "/sandbox/th-12/driver-commands"
    );
    assert_eq!(
        paths::driver_command_ack("th-12", 7),
        "/sandbox/th-12/driver-commands/7:ack"
    );
    assert_eq!(paths::limits("th-12"), "/sandbox/th-12/limits");
    assert_eq!(
        paths::session_archive("th-12"),
        "/sandbox/th-12/session-archive"
    );
    assert_eq!(
        paths::full(paths::COMMANDS),
        "/api/internal/sandbox/commands"
    );
    assert_eq!(paths::sandbox("th-12"), "/sandbox/th-12");
    assert_eq!(paths::ALL.len(), 19);
    assert_eq!(paths::TUNNEL_IDENTITIES, "/sandbox/v1/tunnel-identities");
    assert_eq!(paths::RUNNER, "/sandbox/runners/{name}");
    assert_eq!(
        paths::RUNNER_SECRET,
        "/sandbox/runners/{name}/secrets/{secret}"
    );
    assert_eq!(
        paths::runner_secret("mac-mini", "repo_token"),
        "/sandbox/runners/mac-mini/secrets/repo_token"
    );
    let unique: std::collections::BTreeSet<_> = paths::ALL.iter().collect();
    assert_eq!(unique.len(), paths::ALL.len());
}

#[test]
fn internal_errors_have_fixed_statuses() {
    let table: Vec<(InternalErrorCode, u16, &str)> = vec![
        (InternalErrorCode::Forbidden, 403, "forbidden"),
        (InternalErrorCode::NotFound, 404, "not_found"),
        (InternalErrorCode::StaleGeneration, 409, "stale_generation"),
        (InternalErrorCode::ScrubPending, 409, "scrub_pending"),
        (InternalErrorCode::RunnerOwned, 409, "runner_owned"),
        (InternalErrorCode::StaleEpoch, 409, "stale_epoch"),
        (
            InternalErrorCode::RunnerIdentityChanged,
            409,
            "runner_identity_changed",
        ),
        (InternalErrorCode::RunnerRetired, 409, "runner_retired"),
        (InternalErrorCode::LeaseMoved, 410, "lease_moved"),
        (InternalErrorCode::GrantRevoked, 410, "grant_revoked"),
        (
            InternalErrorCode::HarnessContentGone,
            410,
            "harness_content_gone",
        ),
        (
            InternalErrorCode::CredentialConflict,
            409,
            "credential_conflict",
        ),
        (
            InternalErrorCode::RunnerUnconfirmed,
            403,
            "runner_unconfirmed",
        ),
        (
            InternalErrorCode::RunnerKeyChanged,
            403,
            "runner_key_changed",
        ),
        (
            InternalErrorCode::RunnerProofInvalid,
            401,
            "runner_proof_invalid",
        ),
        (InternalErrorCode::RunnerNotBound, 403, "runner_not_bound"),
        (
            InternalErrorCode::PairedHostRefused,
            422,
            "paired_host_refused",
        ),
        (
            InternalErrorCode::PairedKindRefused,
            422,
            "paired_kind_refused",
        ),
        (InternalErrorCode::InvalidRequest, 422, "validation_failed"),
        (
            InternalErrorCode::IdempotencyKeyRequired,
            428,
            "precondition_required",
        ),
        (
            InternalErrorCode::SandboxTerminated,
            409,
            "sandbox_terminated",
        ),
        (
            InternalErrorCode::TunnelUnavailable,
            503,
            "tunnel_unavailable",
        ),
        (InternalErrorCode::Unavailable, 503, "service_unavailable"),
    ];
    assert_eq!(table.len(), InternalErrorCode::ALL.len());
    for (code, status, wire) in table {
        assert_eq!(code.status(), status);
        assert_eq!(code.as_str(), wire);
    }
    let p = InternalProblem::new(
        InternalErrorCode::LeaseMoved,
        Some("fence 40 is not live".into()),
    );
    insta::assert_json_snapshot!("problem_lease_moved", roundtrip(&p));
    // The profile member of `runner_not_bound` is additive and absent elsewhere.
    let named =
        InternalProblem::new(InternalErrorCode::RunnerNotBound, None).with_profile("remote");
    let wire = serde_json::to_value(&named).unwrap();
    assert_eq!(wire["code"], "runner_not_bound");
    assert_eq!(wire["status"], 403);
    assert_eq!(wire["profile"], "remote");
    assert!(serde_json::to_value(&p).unwrap().get("profile").is_none());
}

#[test]
fn threads_errors_map_to_codes_and_reasons() {
    let table: Vec<(ThreadsError, ErrorCode, Option<&str>)> = vec![
        (
            ThreadsError::AgentUnavailable,
            ErrorCode::ValidationFailed,
            Some("agent_unavailable"),
        ),
        (
            ThreadsError::UncommittedChanges,
            ErrorCode::Conflict,
            Some("uncommitted_changes"),
        ),
        (
            ThreadsError::NoEligibleSeat,
            ErrorCode::Conflict,
            Some("no_eligible_seat"),
        ),
        (
            ThreadsError::StaleGeneration,
            ErrorCode::Conflict,
            Some("stale_generation"),
        ),
        (
            ThreadsError::LeaseMoved,
            ErrorCode::Conflict,
            Some("lease_moved"),
        ),
        (
            ThreadsError::ScrubPending,
            ErrorCode::Conflict,
            Some("scrub_pending"),
        ),
        (
            ThreadsError::RunnerUpdateRequired,
            ErrorCode::ValidationFailed,
            Some("runner_update_required"),
        ),
        (
            ThreadsError::SeatStoreUnconfigured,
            ErrorCode::ServiceUnavailable,
            Some("seat_store_unconfigured"),
        ),
        (
            ThreadsError::AgentsFrozen,
            ErrorCode::Forbidden,
            Some("agents_frozen"),
        ),
        (
            ThreadsError::BucketInUse,
            ErrorCode::Conflict,
            Some("bucket_in_use"),
        ),
        (
            ThreadsError::RunnerManaged,
            ErrorCode::Conflict,
            Some("runner_managed"),
        ),
        (
            ThreadsError::RunnerInUse { running: 2 },
            ErrorCode::Conflict,
            Some("runner_in_use"),
        ),
        (ThreadsError::NotFound, ErrorCode::NotFound, None),
        (ThreadsError::Disabled, ErrorCode::ServiceUnavailable, None),
    ];
    assert_eq!(
        ThreadsError::RunnerInUse { running: 2 }.to_string(),
        "Drain it first: 2 threads are running"
    );
    assert_eq!(
        ThreadsError::RunnerInUse { running: 1 }.to_string(),
        "Drain it first: 1 thread is running"
    );
    for (err, code, reason) in table {
        assert_eq!(err.error_code(), code, "{err}");
        assert_eq!(err.reason(), reason, "{err}");
    }
}

#[test]
fn enums_use_snake_case_strings_and_parse_back() {
    assert_eq!(
        serde_json::to_value(ThreadStatus::Provisioning).unwrap(),
        json!("provisioning")
    );
    assert_eq!(
        serde_json::to_value(SandboxSize::S4x16).unwrap(),
        json!("4x16")
    );
    assert_eq!(
        serde_json::to_value(SandboxState::SuspendedHot).unwrap(),
        json!("suspended_hot")
    );
    assert_eq!(
        serde_json::to_value(ApprovalKind::Question).unwrap(),
        json!("question")
    );
    for s in ThreadStatus::ALL {
        assert_eq!(ThreadStatus::from_str(s.as_str()), Ok(*s));
        assert_eq!(serde_json::to_value(s).unwrap(), json!(s.as_str()));
    }
    assert!(ThreadStatus::from_str("Running").is_err());
    assert_eq!(ThreadStatus::ALL.len(), 8);
    assert!(ThreadStatus::Done.is_terminal() && !ThreadStatus::Idle.is_terminal());
    assert_eq!(wrapt_threads_api::sandbox_id(12), "th-12");
    assert_eq!(wrapt_threads_api::PREFIX.as_str(), "TH");
}

#[test]
fn library_skills_are_a_manifest_that_older_documents_lack() {
    use internal::{BindingLibrarySkill, CAPABILITY_SKILLS_V1};
    let mut b = binding();
    // No library skills: the document is as it was before ADR-0094.
    assert!(
        serde_json::to_value(&b)
            .unwrap()
            .get("library_skills")
            .is_none()
    );
    b.library_skills = vec![BindingLibrarySkill {
        name: "release-notes".into(),
        version: 2,
        digest: "a".repeat(64),
        size: 1234,
    }];
    let value = serde_json::to_value(&b).unwrap();
    assert_eq!(
        value["library_skills"],
        serde_json::json!([{"name": "release-notes", "version": 2, "digest": "a".repeat(64), "size": 1234}])
    );
    let read: ThreadBinding = serde_json::from_value(value).unwrap();
    assert_eq!(read, b);
    // A machine report without capabilities reads as announcing none.
    let mut m = serde_json::to_value(machine()).unwrap();
    assert!(m.get("capabilities").is_none());
    assert!(
        serde_json::from_value::<MachineInfo>(m.clone())
            .unwrap()
            .capabilities
            .is_empty()
    );
    m["capabilities"] = serde_json::json!([CAPABILITY_SKILLS_V1]);
    assert_eq!(
        serde_json::from_value::<MachineInfo>(m)
            .unwrap()
            .capabilities,
        ["skills_v1"]
    );
}

#[test]
fn state_report_unsupported_is_additive_and_optional() {
    use internal::UnsupportedFeature;
    // An older control plane omits the field: it decodes as none and is not written back.
    let old = serde_json::json!({
        "generation": 3, "transition": "observe", "attempt": 1, "state": "suspended_hot"
    });
    let r: StateReport = serde_json::from_value(old).unwrap();
    assert_eq!(r.unsupported, None);
    assert!(
        serde_json::to_value(&r)
            .unwrap()
            .get("unsupported")
            .is_none()
    );
    let cold = StateReport {
        epoch: None,
        runner_user: None,
        generation: 4,
        transition: Transition::Observe,
        attempt: 1,
        state: SandboxState::SuspendedHot,
        machine: None,
        workspace_ref: Some("harness-ws-th-12-g1".into()),
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: Some(UnsupportedFeature::Snapshots),
    };
    insta::assert_json_snapshot!("state_report_unsupported_snapshots", roundtrip(&cold));
}

fn harness() -> internal::BindingHarness {
    use internal::{
        BindingAgentConfig, BindingEnvValue, BindingHarnessSkill, BindingHook, BindingMcpServer,
        BindingRepositoryKey, BindingStep, BindingStepRun,
    };
    internal::BindingHarness {
        plugin: "acme-harness".into(),
        version: "1.2.0".into(),
        digest: "b".repeat(64),
        skills: vec![BindingHarnessSkill {
            name: "triage-notes".into(),
            digest: "c".repeat(64),
            size: 321,
        }],
        agent_config: vec![BindingAgentConfig {
            name: "AGENTS.md".into(),
            markdown: "# Acme rules\n".into(),
        }],
        settings: Some(json!({"env": {"ACME_MODE": "on"}})),
        mcp_servers: vec![BindingMcpServer {
            id: "acme-docs".into(),
            command: Some("acme-mcp".into()),
            args: vec!["--stdio".into()],
            url: None,
            env: [
                (
                    "ACME_KEY".to_owned(),
                    BindingEnvValue::Credential {
                        credential: "acme-key".into(),
                        field: "value".into(),
                    },
                ),
                (
                    "ACME_REGION".to_owned(),
                    BindingEnvValue::Literal {
                        literal: "eu".into(),
                    },
                ),
            ]
            .into(),
            enabled_tools: vec!["acme_search".into()],
        }],
        hooks: vec![BindingHook {
            event: "SessionStart".into(),
            command: "acme-hook start".into(),
        }],
        steps: vec![BindingStep {
            id: "bootstrap".into(),
            phase: "before_agent".into(),
            title: "Bootstrap Acme".into(),
            when_repository_key: Some("acme".into()),
            run: BindingStepRun::Argv {
                argv: vec!["acme".into(), "init".into()],
            },
            timeout_secs: 120,
            fatal: false,
        }],
        repository: vec![BindingRepositoryKey {
            key: "acme".into(),
            ty: "bool".into(),
            description: "Use Acme".into(),
        }],
        egress: vec!["api.acme.example".into()],
    }
}

#[test]
fn harnesses_are_omitted_when_empty_and_additive_when_present() {
    use internal::CAPABILITY_HARNESS_V1;
    assert_eq!(CAPABILITY_HARNESS_V1, "harness_v1");
    let mut b = binding();
    // No harness content: the document is byte-identical to the one before PL6.
    assert!(serde_json::to_value(&b).unwrap().get("harnesses").is_none());
    b.harnesses = vec![harness()];
    let value = serde_json::to_value(&b).unwrap();
    insta::assert_json_snapshot!("thread_binding_harness", value["harnesses"]);
    assert_eq!(
        value["harnesses"][0]["steps"][0]["when"]["repository_key"],
        "acme"
    );
    assert_eq!(value["harnesses"][0]["steps"][0]["run"]["argv"][1], "init");
    let read: ThreadBinding = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(read, b);
    // An older reader (this struct without the field) ignores it: simulated by an old document.
    let mut old = value;
    old.as_object_mut().unwrap().remove("harnesses");
    assert!(
        serde_json::from_value::<ThreadBinding>(old)
            .unwrap()
            .harnesses
            .is_empty()
    );
}

#[test]
fn harness_binding_has_no_secret_key_and_env_is_mapped() {
    let value = serde_json::to_value(harness()).unwrap();
    fn keys(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, v) in m {
                    out.push(k.to_lowercase());
                    keys(v, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|v| keys(v, out)),
            _ => {}
        }
    }
    let mut all = Vec::new();
    keys(&value, &mut all);
    for key in &all {
        for word in [
            "secret",
            "token",
            "password",
            "ciphertext",
            "api_key",
            "bearer",
        ] {
            assert!(!key.contains(word), "harness key {key} mentions {word}");
        }
    }
    let env = &value["mcp_servers"][0]["env"];
    assert_eq!(
        env["ACME_KEY"],
        json!({"credential": "acme-key", "field": "value"})
    );
    assert_eq!(env["ACME_REGION"], json!({"literal": "eu"}));
    assert_eq!(
        value["mcp_servers"][0]["enabled_tools"],
        json!(["acme_search"])
    );
}

#[test]
fn an_mcp_server_without_enabled_tools_reads_and_writes_as_before() {
    let s: internal::BindingMcpServer =
        serde_json::from_value(json!({"id": "x", "command": "c"})).unwrap();
    assert!(s.enabled_tools.is_empty());
    assert_eq!(
        serde_json::to_value(&s).unwrap(),
        json!({"id": "x", "command": "c"})
    );
}

#[test]
fn skill_query_plugin_fields_are_optional_and_the_harness_route_has_a_path() {
    use internal::SkillQuery;
    let old: SkillQuery = serde_json::from_value(json!({"generation": 3})).unwrap();
    assert_eq!(old.plugin, None);
    assert_eq!(old.plugin_version, None);
    assert_eq!(
        serde_json::to_value(&old).unwrap(),
        json!({"generation": 3})
    );
    let q = SkillQuery {
        generation: 3,
        plugin: Some("acme-harness".into()),
        plugin_version: Some("1.2.0".into()),
    };
    assert_eq!(
        serde_json::to_value(&q).unwrap(),
        json!({"generation": 3, "plugin": "acme-harness", "plugin_version": "1.2.0"})
    );
    assert_eq!(
        internal::paths::harness_skill("th-12", "acme-harness", "1.2.0", "triage-notes"),
        "/sandbox/th-12/harness-skills/acme-harness/1%2E2%2E0/triage-notes"
    );
    // A guest-supplied segment cannot shape the path.
    assert_eq!(
        internal::paths::harness_skill("th-12", "a/b", "1.0.0+x", "n"),
        "/sandbox/th-12/harness-skills/a%2Fb/1%2E0%2E0%2Bx/n"
    );
}

#[test]
fn harness_content_gone_is_a_conflict_with_a_reason() {
    let e = ThreadsError::HarnessContentGone;
    assert_eq!(e.reason(), Some("harness_content_gone"));
    assert_eq!(e.error_code(), ErrorCode::Conflict);
}

#[test]
fn harness_content_too_large_is_a_conflict_with_a_reason() {
    let e = ThreadsError::HarnessContentTooLarge("acme-big 300 KiB".into());
    assert_eq!(e.reason(), Some("harness_content_too_large"));
    assert_eq!(e.error_code(), ErrorCode::Conflict);
}

#[test]
fn runner_fields_are_additive_and_the_runner_list_is_comma_separated() {
    // An old control plane's report (no epoch) still parses; a new one's epoch round-trips.
    let old: StateReport = serde_json::from_value(serde_json::json!({
        "generation": 1, "transition": "attach", "attempt": 1, "state": "ready"
    }))
    .unwrap();
    assert_eq!(old.epoch, None);
    let q = wrapt_threads_api::internal::CommandsQuery {
        runner: Some("default, lima,default".into()),
        owner: Some("o1".into()),
        ..Default::default()
    };
    assert_eq!(q.runners(), ["default", "lima"]);
    assert!(
        wrapt_threads_api::internal::CommandsQuery::default()
            .runners()
            .is_empty()
    );
    let ok = AllowedFor {
        mode: AllowedMode::Listed,
        users: vec![uuid::Uuid::from_u128(7)],
    };
    assert!(ok.permits(uuid::Uuid::from_u128(7), false));
    assert!(!ok.permits(uuid::Uuid::from_u128(8), false));
    assert!(ok.permits(uuid::Uuid::from_u128(8), true));
}

/// OS4d: the member count and the runner's OS user are additive. The shapes below are frozen as
/// today's core and control plane send them; they must keep decoding, and a field that is not
/// set must not appear on the wire (an older peer sees the shape it knows).
#[test]
fn the_host_runner_fields_are_additive() {
    let old_command = serde_json::json!({
        "sandbox": "th-12", "thread": "TH-12", "generation": 3, "desired": "suspended",
        "state": "ready", "attempt": 0, "size": "4x16", "image_channel": "stable",
        "repos": []
    });
    let read: SandboxCommand = serde_json::from_value(old_command).unwrap();
    assert_eq!(read.instance_members, None);
    assert_eq!(read.runner, None);
    let out = serde_json::to_value(&read).unwrap();
    assert!(out.get("instance_members").is_none(), "{out}");
    let mut with = read.clone();
    with.instance_members = Some(1);
    assert_eq!(serde_json::to_value(&with).unwrap()["instance_members"], 1);

    let old_report = serde_json::json!({
        "generation": 3, "transition": "attach", "attempt": 1, "state": "ready"
    });
    let read: StateReport = serde_json::from_value(old_report).unwrap();
    assert_eq!(read.runner_user, None);
    assert!(
        serde_json::to_value(&read)
            .unwrap()
            .get("runner_user")
            .is_none()
    );
    let mut with = read.clone();
    with.runner_user = Some("wp-agent".into());
    assert_eq!(
        serde_json::to_value(&with).unwrap()["runner_user"],
        "wp-agent"
    );
}

#[test]
fn the_host_error_reason_is_stable() {
    assert_eq!(
        ThreadsError::HostRunnerDisabled.reason(),
        Some("host_runner_disabled")
    );
}

#[test]
fn runner_secret_dtos_never_show_the_value() {
    use wrapt_threads_api::internal::{RunnerSecretDelivery, RunnerSecretQuery};
    use wrapt_threads_api::{RunnerSecretNames, SetRunnerSecret};
    const V: &str = "ghp_fictionalMARKERvalue0123";
    // The admin body takes `value`, refuses anything else, and its Debug is redacted.
    let body: SetRunnerSecret = serde_json::from_value(json!({"value": V})).unwrap();
    assert!(!format!("{body:?}").contains(V));
    assert!(serde_json::from_value::<SetRunnerSecret>(json!({"value": V, "x": 1})).is_err());
    assert!(serde_json::from_value::<SetRunnerSecret>(json!({})).is_err());
    // The delivery is the one place the value is written; its Debug is redacted.
    let d = RunnerSecretDelivery::new(V);
    assert!(!format!("{d:?}").contains(V));
    assert_eq!(serde_json::to_value(&d).unwrap(), json!({"value": V}));
    // The listing is names only.
    let names = RunnerSecretNames {
        names: vec!["a".into(), "b".into()],
    };
    assert_eq!(
        serde_json::to_value(&names).unwrap(),
        json!({"names": ["a", "b"]})
    );
    // The query names the owner incarnation; it is optional (the legacy owner).
    let q: RunnerSecretQuery = serde_json::from_value(json!({"owner": "o1"})).unwrap();
    assert_eq!(q.owner.as_deref(), Some("o1"));
    let q: RunnerSecretQuery = serde_json::from_value(json!({})).unwrap();
    assert_eq!(q.owner, None);
}

#[test]
fn a_finished_subagent_event_carries_only_an_end_status() {
    // `running` and `waiting` are never sent; the schema says so now, while it is new.
    let ok = json!({"tool_use_id": "toolu_a", "status": "stopped", "seq": 4});
    let parsed: wrapt_threads_api::SubagentFinishedV1 = serde_json::from_value(ok.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed).unwrap(), ok);
    for status in ["running", "waiting"] {
        let bad = json!({"tool_use_id": "toolu_a", "status": status, "seq": 4});
        assert!(
            serde_json::from_value::<wrapt_threads_api::SubagentFinishedV1>(bad).is_err(),
            "{status}"
        );
    }
}
