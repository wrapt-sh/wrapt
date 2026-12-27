//! The contract's wire shapes: serde round trips, redaction, error codes and event schemas.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode};
use wrapt_integrations_api::domain::{
    GithubRepoAccess, RepoTokenRequest, RevokeReason, RevokeThreadTokens,
};
use wrapt_integrations_api::dto::{
    AuthMode, CatalogEntry, ConnectRequest, Connection, ConnectionEmail, ConnectionId, Descriptor,
    EmailState, GMAIL_SEND_SCOPE, PersonRef, ReconnectRequest, ScopeKind, Status, StreamStatus,
};
use wrapt_integrations_api::events::{
    ConnectionFacts, ConnectionReauthRequiredV1, ConnectionStatusChangedV1, GithubBranchSyncedV1,
    GithubCheckSuiteSyncedV1, GithubHeadRepository, GithubPullRequestSyncedV1, GithubRepository,
    GoogleAttendee, GoogleCalendarEvent, GoogleCalendarEventSyncedV1, GoogleCalendarResyncedV1,
    GoogleConference, GoogleEntryPoint, GoogleEventTime, GoogleMeetRecording,
    GoogleMeetRecordingSyncedV1, GooglePerson, GranolaNoteSyncedV1, Origin, ProviderDegradedV1,
    PullRequestState, ZoomRecordingFileV1, ZoomRecordingSyncedV1,
};
use wrapt_integrations_api::sdk::{
    ConnCtx, ConnSelector, ConnectInput, ConnectionInfo, ConnectorError, CredentialKind, Host,
    InitialCredential, IssuedToken, LifecycleChange, NewTrackedToken, NormalizedItem,
    RevocationSummary, SyncMode, TokenSet, TokenSource, TrackedTokenQuery, TrackedTokenState,
};
use wrapt_integrations_api::{IntegrationsError, MODULE, RepoTokenOutcome, SecretValue};

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn descriptor() -> Descriptor {
    Descriptor {
        id: "github".into(),
        name: "GitHub".into(),
        auth_mode: AuthMode::AppInstallation,
        scope_kinds: vec![ScopeKind::Org],
        config_schema: json!({"type": "object"}),
        secret_names: vec!["webhook_secret".into()],
        required_secrets: vec![],
        streams: vec!["github_pull_request".into(), "github_branch".into()],
        max_body_bytes: 5 * 1024 * 1024,
        mark: None,
        logo: None,
    }
}

fn pull_request() -> GithubPullRequestSyncedV1 {
    GithubPullRequestSyncedV1 {
        connection_id: Uuid::nil(),
        installation_id: 42,
        repository: GithubRepository {
            id: 7,
            full_name: "acme/widgets".into(),
            default_branch: "main".into(),
            private: true,
        },
        number: 12,
        url: "https://github.example/acme/widgets/pull/12".into(),
        title: "Add widgets".into(),
        body: "Closes T-1".into(),
        body_truncated: false,
        state: PullRequestState::Open,
        draft: false,
        merged: false,
        merged_at: None,
        closed_at: None,
        head_ref: "feature".into(),
        head_sha: "abc123".into(),
        head_repo: None,
        base_ref: "main".into(),
        author_login: "octo".into(),
        updated_at: ts("2026-10-26T10:00:00.123Z"),
        action: Some("opened".into()),
        origin: Origin::Webhook,
        delivery_id: Some("d-1".into()),
        sender_login: Some("octo".into()),
    }
}

#[test]
fn module_name_is_integrations() {
    assert_eq!(MODULE, "integrations");
}

#[test]
fn status_and_scope_round_trip_through_their_stored_strings() {
    for status in Status::ALL {
        assert_eq!(Status::parse(status.as_str()), Some(status));
        assert_eq!(
            serde_json::to_value(status).unwrap(),
            json!(status.as_str())
        );
    }
    assert_eq!(Status::parse("nope"), None);
    assert!(Status::Active.is_active() && !Status::Paused.is_active());
    for scope in [ScopeKind::Org, ScopeKind::User] {
        assert_eq!(ScopeKind::parse(scope.as_str()), Some(scope));
    }
    for mode in [
        SyncMode::Backfill,
        SyncMode::Reconcile,
        SyncMode::Incremental,
    ] {
        assert_eq!(SyncMode::parse(mode.as_str()), Some(mode));
    }
    for kind in [
        CredentialKind::Oauth,
        CredentialKind::OauthRefresh,
        CredentialKind::ApiKey,
        CredentialKind::AppInstallation,
        CredentialKind::WebhookSecret,
        CredentialKind::PoolCredential,
    ] {
        assert_eq!(CredentialKind::parse(kind.as_str()), Some(kind));
    }
}

#[test]
fn catalog_entry_round_trips_flat() {
    let entry = CatalogEntry {
        descriptor: descriptor(),
        configured: true,
    };
    let v = serde_json::to_value(&entry).unwrap();
    assert_eq!(v["id"], "github");
    assert_eq!(v["configured"], true);
    assert_eq!(v["auth_mode"], "app_installation");
    let back: CatalogEntry = serde_json::from_value(v).unwrap();
    assert_eq!(back, entry);
}

#[test]
fn connection_round_trips_and_has_no_secret_fields() {
    let c = Connection {
        id: ConnectionId::new(),
        provider: "github".into(),
        provider_name: "GitHub".into(),
        scope_kind: ScopeKind::Org,
        owner: None,
        external_account_id: "42".into(),
        display_name: "acme".into(),
        granted_scopes: vec!["contents:read".into()],
        status: Status::NeedsReauth,
        status_detail: Some("app_key_rejected".into()),
        last_error: None,
        streams: vec![StreamStatus {
            stream: "github_pull_request".into(),
            status: "idle".into(),
            last_success_at: Some(ts("2026-10-26T09:00:00Z")),
            last_run_at: None,
            last_error: None,
        }],
        webhook_path: Some("/v1/github/tok".into()),
        config: json!({"installation_id": "42"})
            .as_object()
            .cloned()
            .unwrap(),
        configured_by_environment: true,
        email: None,
        created_at: ts("2026-10-26T08:00:00Z"),
        updated_at: ts("2026-10-26T09:00:00Z"),
    };
    let v = serde_json::to_value(&c).unwrap();
    // `email` is present only for a Google user connection.
    assert!(v.get("email").is_none());
    assert_eq!(v["config"], json!({"installation_id": "42"}));
    assert_eq!(v["configured_by_environment"], true);
    assert!(v.get("secrets").is_none() && v.get("ciphertext").is_none());
    assert_eq!(v["status"], "needs_reauth");
    assert_eq!(serde_json::from_value::<Connection>(v).unwrap(), c);
    let owned = Connection {
        owner: Some(PersonRef {
            id: wrapt_core::id::UserId::new(),
            name: "Ada".into(),
        }),
        scope_kind: ScopeKind::User,
        ..c
    };
    let back: Connection = serde_json::from_value(serde_json::to_value(&owned).unwrap()).unwrap();
    assert_eq!(back, owned);
}

#[test]
fn request_dtos_refuse_unknown_fields() {
    let ok = json!({"provider": "acme", "scope_kind": "org", "config": {"product_id": "p"},
        "secrets": {"token": "s3cret"}});
    let req: ConnectRequest = serde_json::from_value(ok.clone()).unwrap();
    assert_eq!(req.provider, "acme");
    assert_eq!(req.secrets["token"].expose(), "s3cret");

    let mut bad = ok;
    bad["surprise"] = json!(1);
    assert!(serde_json::from_value::<ConnectRequest>(bad).is_err());
    assert!(serde_json::from_value::<ReconnectRequest>(json!({"secrets": {}, "x": 1})).is_err());
    assert!(
        serde_json::from_value::<ConnectRequest>(json!({"provider": "x", "scope_kind": "team"}))
            .is_err()
    );
    // Config and secrets are optional.
    let min: ConnectRequest =
        serde_json::from_value(json!({"provider": "github", "scope_kind": "org"})).unwrap();
    assert!(min.config.is_empty() && min.secrets.is_empty());
}

#[test]
fn secrets_are_redacted_in_debug_and_never_serialize() {
    let req: ConnectRequest = serde_json::from_value(json!({
        "provider": "acme", "scope_kind": "org", "secrets": {"token": "hunter2-very-secret"}
    }))
    .unwrap();
    assert!(!format!("{req:?}").contains("hunter2"));
    assert!(!format!("{:?}", SecretValue::new("hunter2")).contains("hunter2"));

    let input = ConnectInput {
        secrets: [("token".to_owned(), SecretString::from("hunter2"))].into(),
        ..ConnectInput::default()
    };
    let shown = format!("{input:?}");
    assert!(!shown.contains("hunter2") && shown.contains("token"));
    let cred = InitialCredential {
        kind: CredentialKind::ApiKey,
        secret: SecretString::from("hunter2"),
        access_expires_at: None,
        refresh_expires_at: None,
    };
    assert!(!format!("{cred:?}").contains("hunter2"));
    let issued = IssuedToken {
        token: SecretString::from("hunter2"),
        expires_at: None,
        refresh_token: Some(SecretString::from("hunter3")),
        refresh_expires_at: None,
        scopes: Vec::new(),
    };
    let shown = format!("{issued:?}");
    assert!(!shown.contains("hunter"));
    let set = TokenSet {
        access_token: SecretString::from("hunter2"),
        expires_at: None,
        refresh_token: Some(SecretString::from("hunter3")),
        refresh_expires_at: None,
        scopes: vec![],
    };
    assert!(!format!("{set:?}").contains("hunter"));
}

#[test]
fn repo_token_outcome_redacts_the_token_in_debug() {
    let issued = RepoTokenOutcome::Issued {
        token: SecretString::from("ghs_supersecret"),
        expires_at: ts("2026-10-26T11:00:00Z"),
        repositories: vec!["acme/widgets".into()],
        denied: vec!["acme/other".into()],
        public_read_only: vec!["acme/site".into()],
    };
    let shown = format!("{issued:?}");
    assert!(!shown.contains("ghs_supersecret"));
    assert!(shown.contains("acme/widgets") && shown.contains("[redacted]"));
    assert!(shown.contains("acme/site"));
    assert_eq!(issued.clone(), issued);
    assert_ne!(RepoTokenOutcome::NotConfigured, issued);
}

#[test]
fn repo_token_request_carries_the_public_write_block() {
    let req = RepoTokenRequest {
        repositories: vec!["acme/widgets".into()],
        purpose: "TH-1".into(),
        block_public_writes: true,
    };
    assert!(req.block_public_writes);
    assert_ne!(
        req,
        RepoTokenRequest {
            block_public_writes: false,
            ..req.clone()
        }
    );
}

#[test]
fn no_write_token_has_no_token_and_compares_by_its_lists() {
    let none = RepoTokenOutcome::NoWriteToken {
        public_read_only: vec!["acme/site".into()],
        denied: vec!["acme/other".into()],
    };
    let shown = format!("{none:?}");
    assert!(shown.contains("NoWriteToken") && shown.contains("acme/site"));
    assert!(!shown.contains("token:"));
    assert_eq!(none.clone(), none);
    assert_ne!(
        none,
        RepoTokenOutcome::NoWriteToken {
            public_read_only: vec![],
            denied: vec!["acme/other".into()],
        }
    );
    assert_ne!(
        none,
        RepoTokenOutcome::Denied {
            denied: vec!["acme/other".into()]
        }
    );
}

#[test]
fn errors_have_stable_codes_and_map_to_adr_0004() {
    let all = [
        (
            IntegrationsError::UnknownProvider,
            "unknown_provider",
            ErrorCode::ValidationFailed,
        ),
        (
            IntegrationsError::InvalidConfig(vec![FieldError::new("/config/x", "required", "x")]),
            "invalid_config",
            ErrorCode::ValidationFailed,
        ),
        (
            IntegrationsError::MissingSecret("token".into()),
            "missing_secret",
            ErrorCode::ValidationFailed,
        ),
        (
            IntegrationsError::UnsupportedScope,
            "unsupported_scope",
            ErrorCode::ValidationFailed,
        ),
        (
            IntegrationsError::KeyMissing,
            "integrations_key_missing",
            ErrorCode::Conflict,
        ),
        (
            IntegrationsError::ProviderRejected("401".into()),
            "provider_rejected",
            ErrorCode::ValidationFailed,
        ),
        (
            IntegrationsError::ProviderUnavailable,
            "provider_unavailable",
            ErrorCode::ServiceUnavailable,
        ),
        (
            IntegrationsError::NotFound,
            "not_found",
            ErrorCode::NotFound,
        ),
        (
            IntegrationsError::Forbidden,
            "forbidden",
            ErrorCode::Forbidden,
        ),
        (
            IntegrationsError::Unavailable,
            "unavailable",
            ErrorCode::ServiceUnavailable,
        ),
        (IntegrationsError::Internal, "internal", ErrorCode::Internal),
    ];
    for (error, code, mapped) in all {
        assert_eq!(error.code(), code);
        assert_eq!(error.error_code(), mapped);
        assert!(!error.to_string().is_empty());
    }
}

#[test]
fn pull_request_event_round_trips_and_has_a_schema() {
    let pr = pull_request();
    let v = serde_json::to_value(&pr).unwrap();
    assert_eq!(v["origin"], "webhook");
    assert_eq!(v["state"], "open");
    assert_eq!(v["body_truncated"], false);
    assert_eq!(v["action"], "opened");
    assert_eq!(
        serde_json::from_value::<GithubPullRequestSyncedV1>(v).unwrap(),
        pr
    );
    // Backfilled items have no action or delivery.
    let backfilled = GithubPullRequestSyncedV1 {
        action: None,
        origin: Origin::Backfill,
        delivery_id: None,
        sender_login: None,
        ..pr
    };
    let v = serde_json::to_value(&backfilled).unwrap();
    assert!(v["action"].is_null() && v["delivery_id"].is_null());
    assert_eq!(v["origin"], "backfill");
    let schema = schemars::schema_for!(GithubPullRequestSyncedV1);
    let text = serde_json::to_string(&schema).unwrap();
    assert!(text.contains("body_truncated") && text.contains("delivery_id"));
}

#[test]
fn connection_and_provider_event_payloads_have_schemas_and_round_trip() {
    let facts = ConnectionFacts {
        connection_id: Uuid::nil(),
        provider: "github".into(),
        scope_kind: ScopeKind::Org,
        display_name: "acme".into(),
    };
    let reauth = ConnectionReauthRequiredV1 {
        connection: facts.clone(),
        recipients: vec![Uuid::nil()],
    };
    let v = serde_json::to_value(&reauth).unwrap();
    assert_eq!(v["provider"], "github");
    assert_eq!(v["recipients"].as_array().unwrap().len(), 1);
    assert_eq!(
        serde_json::from_value::<ConnectionReauthRequiredV1>(v).unwrap(),
        reauth
    );
    let changed = ConnectionStatusChangedV1 {
        connection: facts,
        from: Some(Status::Active),
        to: Status::NeedsReauth,
        detail: Some("invalid_grant".into()),
    };
    let v = serde_json::to_value(&changed).unwrap();
    assert_eq!(
        (v["from"].as_str(), v["to"].as_str()),
        (Some("active"), Some("needs_reauth"))
    );
    assert_eq!(
        serde_json::from_value::<ConnectionStatusChangedV1>(v).unwrap(),
        changed
    );
    let degraded = ProviderDegradedV1 {
        provider: "github".into(),
        until: ts("2026-10-26T10:01:00Z"),
        consecutive_failures: 5,
    };
    let v = serde_json::to_value(&degraded).unwrap();
    assert_eq!(
        serde_json::from_value::<ProviderDegradedV1>(v).unwrap(),
        degraded
    );
    for schema in [
        serde_json::to_string(&schemars::schema_for!(ConnectionReauthRequiredV1)).unwrap(),
        serde_json::to_string(&schemars::schema_for!(ConnectionStatusChangedV1)).unwrap(),
        serde_json::to_string(&schemars::schema_for!(ProviderDegradedV1)).unwrap(),
        serde_json::to_string(&schemars::schema_for!(GithubBranchSyncedV1)).unwrap(),
    ] {
        assert!(schema.contains("properties"));
    }
}

#[test]
fn normalized_items_carry_a_stable_subject_key_and_a_version() {
    let item = NormalizedItem::github_pull_request(pull_request());
    assert_eq!(item.subject_key, "github:7:pr:12");
    assert_eq!(
        item.version,
        ts("2026-10-26T10:00:00.123Z").as_jiff().as_millisecond()
    );
    assert_eq!(item.event_type(), "integrations.github_pull_request.synced");
    assert_eq!(item.payload_json().unwrap()["number"], 12);

    let branch = GithubBranchSyncedV1 {
        connection_id: Uuid::nil(),
        installation_id: 42,
        repository: pull_request().repository,
        branch: "feature".into(),
        exists: true,
        head_sha: Some("abc".into()),
        action: None,
        origin: Origin::Reconcile,
        delivery_id: None,
        sender_login: None,
    };
    let item = NormalizedItem::github_branch(branch, 99);
    assert_eq!(item.subject_key, "github:7:branch:feature");
    assert_eq!(item.version, 99);
    assert_eq!(item.event_type(), "integrations.github_branch.synced");
}

fn check_suite() -> GithubCheckSuiteSyncedV1 {
    GithubCheckSuiteSyncedV1 {
        connection_id: Uuid::nil(),
        installation_id: Some(42),
        repository: pull_request().repository,
        head_sha: "abc123".into(),
        suite_id: 9_001,
        app: Some("github-actions".into()),
        status: "completed".into(),
        conclusion: Some("failure".into()),
        latest_check_runs_count: 9,
        updated_at: ts("2026-10-26T10:05:00.250Z"),
        origin: Origin::Webhook,
        delivery_id: Some("dlv-1".into()),
    }
}

#[test]
fn check_suite_event_round_trips_and_is_an_item_per_suite() {
    let suite = check_suite();
    let v = serde_json::to_value(&suite).unwrap();
    assert_eq!(v["suite_id"], 9_001);
    assert_eq!(v["status"], "completed");
    assert_eq!(v["conclusion"], "failure");
    assert_eq!(v["latest_check_runs_count"], 9);
    assert_eq!(v["origin"], "webhook");
    assert_eq!(v["repository"]["full_name"], "acme/widgets");
    assert_eq!(
        serde_json::from_value::<GithubCheckSuiteSyncedV1>(v).unwrap(),
        suite
    );
    // A value GitHub adds later passes through.
    let later = GithubCheckSuiteSyncedV1 {
        status: "waiting".into(),
        conclusion: None,
        app: None,
        origin: Origin::Reconcile,
        delivery_id: None,
        ..suite.clone()
    };
    let v = serde_json::to_value(&later).unwrap();
    assert_eq!(v["status"], "waiting");
    assert!(v["conclusion"].is_null() && v["app"].is_null() && v["delivery_id"].is_null());
    let text = serde_json::to_string(&schemars::schema_for!(GithubCheckSuiteSyncedV1)).unwrap();
    assert!(text.contains("latest_check_runs_count") && text.contains("suite_id"));

    // One subject per suite of the repository; the suite's `updated_at` is the version.
    let item = NormalizedItem::github_check_suite(suite);
    assert_eq!(item.subject_key, "github:7:check_suite:9001");
    assert_eq!(
        item.version,
        ts("2026-10-26T10:05:00.250Z").as_jiff().as_millisecond()
    );
    assert_eq!(item.event_type(), "integrations.github_check_suite.synced");
    assert_eq!(item.payload_json().unwrap()["latest_check_runs_count"], 9);
}

/// A suite read without an App installation (a personal token) has no installation id:
/// the field is `null`, may be absent, and is not required by the schema.
#[test]
fn a_check_suite_without_an_installation_decodes() {
    let suite = GithubCheckSuiteSyncedV1 {
        installation_id: None,
        ..check_suite()
    };
    let mut v = serde_json::to_value(&suite).unwrap();
    assert!(v["installation_id"].is_null());
    assert_eq!(
        serde_json::from_value::<GithubCheckSuiteSyncedV1>(v.clone()).unwrap(),
        suite
    );
    v.as_object_mut().unwrap().remove("installation_id");
    assert_eq!(
        serde_json::from_value::<GithubCheckSuiteSyncedV1>(v).unwrap(),
        suite
    );
    let schema = serde_json::to_value(schemars::schema_for!(GithubCheckSuiteSyncedV1)).unwrap();
    let required = schema["required"].as_array().unwrap();
    assert!(
        !required.iter().any(|f| f == "installation_id"),
        "{required:?}"
    );
    assert!(required.iter().any(|f| f == "suite_id"));
}

#[test]
fn retry_after_parses_seconds_and_http_date() {
    use std::time::Duration;
    use wrapt_integrations_api::sdk::parse_retry_after;
    let now = wrapt_core::time::Timestamp::from_jiff("1994-11-06T08:49:07Z".parse().unwrap());
    assert_eq!(
        parse_retry_after("120", now),
        Some(Duration::from_secs(120))
    );
    assert_eq!(parse_retry_after(" 0 ", now), Some(Duration::ZERO));
    assert_eq!(
        parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", now),
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        parse_retry_after("Sun, 06 Nov 1994 08:00:00 GMT", now),
        Some(Duration::ZERO),
        "a date in the past means now"
    );
    for bad in ["", "soon", "-5", "1.5", "Sun, 99 Nov 1994 08:49:37 GMT"] {
        assert_eq!(parse_retry_after(bad, now), None, "{bad}");
    }
}

fn granola_payload() -> GranolaNoteSyncedV1 {
    GranolaNoteSyncedV1 {
        connection_id: Uuid::nil(),
        note_id: "not_1B2m3N4o5P6q7R".into(),
        created_at: ts("2026-10-26T09:00:00Z"),
        updated_at: ts("2026-10-26T10:00:00.123Z"),
        deleted_at: None,
    }
}

#[test]
fn granola_note_synced_v1_schema() {
    let schema = schemars::schema_for!(GranolaNoteSyncedV1);
    insta::assert_json_snapshot!("granola_note_synced_v1", schema);
}

#[test]
fn granola_note_item_subject_and_version() {
    let item = NormalizedItem::granola_note(granola_payload());
    assert_eq!(item.subject_key, "granola:note:not_1b2m3n4o5p6q7r");
    assert_eq!(
        item.version,
        ts("2026-10-26T10:00:00.123Z").as_jiff().as_millisecond()
    );
    assert_eq!(item.event_type(), "integrations.granola_note.synced");
    let json = item.payload_json().unwrap();
    let mut keys: Vec<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "connection_id",
            "created_at",
            "deleted_at",
            "note_id",
            "updated_at"
        ]
    );
}

#[test]
fn speaker_source_and_attribution_are_tolerant() {
    use wrapt_integrations_api::granola::{GranolaSpeaker, SpeakerAttribution, SpeakerSource};
    let s: GranolaSpeaker = serde_json::from_value(json!({
        "source": "teleport", "attribution": "everyone", "future_field": 1
    }))
    .unwrap();
    assert_eq!(s.source, SpeakerSource::Other("teleport".into()));
    assert_eq!(s.attribution, None);
    let s: GranolaSpeaker =
        serde_json::from_value(json!({"source": "microphone", "attribution": "me"})).unwrap();
    assert_eq!(s.source, SpeakerSource::Microphone);
    assert_eq!(s.attribution, Some(SpeakerAttribution::Me));
    let s: GranolaSpeaker =
        serde_json::from_value(json!({"source": "speaker", "attribution": "them"})).unwrap();
    assert_eq!(s.source, SpeakerSource::Speaker);
    assert_eq!(s.attribution, Some(SpeakerAttribution::Them));
    assert_eq!(
        serde_json::to_value(SpeakerSource::Other("x".into())).unwrap(),
        json!("x")
    );
}

#[test]
fn sync_source_poll_every_defaults_to_none() {
    use async_trait::async_trait;
    use wrapt_integrations_api::sdk::{Budget, ConnCtx, ConnectorError, SyncPage, SyncSource};
    struct Minimal;
    #[async_trait]
    impl SyncSource for Minimal {
        async fn sync(
            &self,
            _cx: &ConnCtx,
            _stream: &str,
            _mode: SyncMode,
            _cursor: Option<serde_json::Value>,
            _budget: Budget,
        ) -> Result<SyncPage, ConnectorError> {
            unreachable!()
        }
    }
    assert_eq!(Minimal.poll_every("anything"), None);
}

#[test]
fn sync_source_poll_every_for_defaults_to_poll_every() {
    use async_trait::async_trait;
    use std::time::Duration;
    use wrapt_integrations_api::sdk::{Budget, ConnCtx, ConnectorError, SyncPage, SyncSource};
    struct Polled;
    #[async_trait]
    impl SyncSource for Polled {
        async fn sync(
            &self,
            _cx: &ConnCtx,
            _stream: &str,
            _mode: SyncMode,
            _cursor: Option<serde_json::Value>,
            _budget: Budget,
        ) -> Result<SyncPage, ConnectorError> {
            unreachable!()
        }
        fn poll_every(&self, stream: &str) -> Option<Duration> {
            (stream == "s").then_some(Duration::from_secs(300))
        }
    }
    let now = Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH);
    for cursor in [None, Some(json!(null)), Some(json!({"hot": true}))] {
        assert_eq!(
            Polled.poll_every_for("s", cursor.as_ref(), now),
            Some(Duration::from_secs(300))
        );
        assert_eq!(Polled.poll_every_for("other", cursor.as_ref(), now), None);
    }
}

#[test]
fn granola_note_debug_has_no_transcript_text() {
    use wrapt_integrations_api::granola::{
        GranolaNote, GranolaPerson, GranolaSpeaker, GranolaTranscriptLine, SpeakerSource,
    };
    let note = GranolaNote {
        id: "not_1B2m3N4o5P6q7R".into(),
        title: Some("Roadmap sync".into()),
        owner: GranolaPerson {
            name: Some("Ada Example".into()),
            email: "ada@acme.example".into(),
        },
        created_at: ts("2026-10-26T09:00:00Z"),
        updated_at: ts("2026-10-26T10:00:00Z"),
        web_url: "https://notes.granola.example/not_1".into(),
        calendar_event: None,
        attendees: vec![GranolaPerson {
            name: None,
            email: "bob@acme.example".into(),
        }],
        folders: vec![],
        summary_text: "SECRET-SUMMARY-WORDS".into(),
        summary_markdown: None,
        transcript: vec![GranolaTranscriptLine {
            speaker: GranolaSpeaker {
                source: SpeakerSource::Microphone,
                attribution: None,
                diarization_label: None,
                name: None,
            },
            text: "SECRET-TRANSCRIPT-WORDS".into(),
            start_time: ts("2026-10-26T09:00:01Z"),
            end_time: ts("2026-10-26T09:00:05Z"),
        }],
    };
    let dbg = format!("{note:?}");
    for leak in [
        "SECRET-TRANSCRIPT-WORDS",
        "SECRET-SUMMARY-WORDS",
        "acme.example",
        "Ada",
    ] {
        assert!(!dbg.contains(leak), "{dbg}");
    }
    assert!(dbg.contains("transcript_lines: 1"), "{dbg}");
    assert!(dbg.contains("not_1B2m3N4o5P6q7R"));
}

// ---- SV3b: Google Calendar (plan D5, D11, D12, D14) ----

fn google_event() -> GoogleCalendarEvent {
    GoogleCalendarEvent {
        id: "evt1".into(),
        ical_uid: Some("evt1@google.example".into()),
        recurring_event_id: Some("series1".into()),
        original_start: Some(GoogleEventTime {
            date_time: Some(ts("2026-10-28T09:00:00Z")),
            date: None,
            time_zone: Some("Europe/Berlin".into()),
        }),
        status: "confirmed".into(),
        visibility: "default".into(),
        minimized: false,
        oversized: false,
        start: Some(GoogleEventTime {
            date_time: Some(ts("2026-10-28T09:00:00Z")),
            date: None,
            time_zone: None,
        }),
        end: Some(GoogleEventTime {
            date_time: None,
            date: Some("2026-10-29".into()),
            time_zone: None,
        }),
        recurrence: vec!["RRULE:FREQ=WEEKLY".into()],
        updated: Some(ts("2026-10-27T08:30:00.250Z")),
        etag: Some("\"3\"".into()),
        sequence: Some(2),
        summary: Some("Quarterly roadmap secret".into()),
        description: Some("Discuss the northwind renewal".into()),
        description_truncated: false,
        location: Some("Room 4".into()),
        organizer: Some(GooglePerson {
            email: Some("maya@wrapt.example".into()),
            display_name: Some("Maya".into()),
            is_self: true,
        }),
        creator: Some(GooglePerson {
            email: Some("maya@wrapt.example".into()),
            display_name: None,
            is_self: true,
        }),
        attendees: vec![GoogleAttendee {
            email: Some("guest@northwind.example".into()),
            display_name: Some("Guest".into()),
            response_status: Some("accepted".into()),
            organizer: false,
            resource: false,
            is_self: false,
            optional: false,
        }],
        attendees_omitted: false,
        conference: Some(GoogleConference {
            solution_type: Some("hangoutsMeet".into()),
            conference_id: Some("abc-defg-hij".into()),
            entry_points: vec![GoogleEntryPoint {
                entry_point_type: "video".into(),
                uri: "https://meet.example/abc-defg-hij".into(),
                meeting_code: None,
                label: None,
            }],
        }),
        hangout_link: Some("https://meet.example/abc-defg-hij".into()),
        event_type: Some("default".into()),
        transparency: Some("opaque".into()),
    }
}

fn google_synced(event: GoogleCalendarEvent) -> GoogleCalendarEventSyncedV1 {
    GoogleCalendarEventSyncedV1 {
        connection_id: Uuid::nil(),
        owner_user_id: Uuid::nil(),
        account_email: Some("maya@wrapt.example".into()),
        calendar_id: "primary".into(),
        listing_id: None,
        event,
    }
}

#[test]
fn google_calendar_event_synced_v1_schema() {
    insta::assert_json_snapshot!(
        "google_calendar_event_synced_v1_schema",
        schemars::schema_for!(GoogleCalendarEventSyncedV1)
    );
}

#[test]
fn google_calendar_event_item_subject_and_version() {
    let payload = google_synced(google_event());
    let item = NormalizedItem::google_calendar_event(payload.clone(), "sub-1", 77);
    assert_eq!(item.subject_key, "google:sub-1:event:evt1");
    assert_eq!(
        item.version,
        ts("2026-10-27T08:30:00.250Z").as_jiff().as_millisecond()
    );
    assert_eq!(
        item.event_type(),
        "integrations.google_calendar_event.synced"
    );
    let json = item.payload_json().unwrap();
    assert_eq!(
        serde_json::from_value::<GoogleCalendarEventSyncedV1>(json).unwrap(),
        payload
    );
    let mut no_updated = google_event();
    no_updated.updated = None;
    let item = NormalizedItem::google_calendar_event(google_synced(no_updated), "sub-1", 77);
    assert_eq!(item.version, 77);
    let with_listing = GoogleCalendarEventSyncedV1 {
        listing_id: Some(Uuid::nil()),
        ..payload
    };
    let v = serde_json::to_value(&with_listing).unwrap();
    assert_eq!(v["listing_id"], Uuid::nil().to_string());
}

#[test]
fn google_calendar_resynced_v1_schema_and_item() {
    insta::assert_json_snapshot!(
        "google_calendar_resynced_v1_schema",
        schemars::schema_for!(GoogleCalendarResyncedV1)
    );
    let r = GoogleCalendarResyncedV1 {
        connection_id: Uuid::nil(),
        owner_user_id: Uuid::nil(),
        calendar_id: "primary".into(),
        listing_id: Uuid::nil(),
        started_at: ts("2026-10-27T10:00:00Z"),
        window_start: ts("2026-10-20T00:00:00Z"),
        item_count: 5,
    };
    let item = NormalizedItem::google_calendar_resynced(r.clone(), "sub-1");
    assert_eq!(item.subject_key, "google:sub-1:calendar:primary");
    assert_eq!(
        item.version,
        ts("2026-10-27T10:00:00Z").as_jiff().as_millisecond()
    );
    assert_eq!(item.event_type(), "integrations.google_calendar.resynced");
    assert_eq!(item.payload_json().unwrap()["item_count"], 5);
}

#[test]
fn minimized_event_serializes_only_ids_times_visibility() {
    let min = GoogleCalendarEvent::minimized_from(&google_event());
    assert!(min.minimized);
    let v = serde_json::to_value(&min).unwrap();
    let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "end",
            "etag",
            "ical_uid",
            "id",
            "minimized",
            "original_start",
            "recurrence",
            "recurring_event_id",
            "sequence",
            "start",
            "status",
            "updated",
            "visibility"
        ]
    );
    for gone in [
        "summary",
        "description",
        "location",
        "organizer",
        "creator",
        "attendees",
        "conference",
        "hangout_link",
        "event_type",
        "transparency",
    ] {
        assert!(v.get(gone).is_none(), "{gone} must not serialize");
    }
    assert_eq!(
        serde_json::from_value::<GoogleCalendarEvent>(v).unwrap(),
        min
    );
}

#[test]
fn google_calendar_event_debug_has_no_content() {
    let text = format!("{:?}", google_event());
    for secret in [
        "Quarterly roadmap secret",
        "northwind renewal",
        "guest@northwind.example",
        "maya@wrapt.example",
        "Room 4",
    ] {
        assert!(!text.contains(secret), "{secret} leaked in Debug");
    }
    assert!(text.contains("evt1"));
}

use std::future::Future as _;

#[test]
fn token_source_webhook_defaults_to_none() {
    struct Plain;
    #[async_trait::async_trait]
    impl TokenSource for Plain {
        async fn access_token(&self) -> Result<SecretString, ConnectorError> {
            Ok(SecretString::from("t".to_owned()))
        }
        async fn rejected(&self, _used: &SecretString) {}
    }
    // The default body never awaits, so one poll completes it (no runtime: the `-api` crate
    // may not depend on tokio, even for tests).
    let mut fut = std::pin::pin!(Plain.webhook());
    let mut task = std::task::Context::from_waker(std::task::Waker::noop());
    match fut.as_mut().poll(&mut task) {
        std::task::Poll::Ready(result) => assert!(result.unwrap().is_none()),
        std::task::Poll::Pending => panic!("the default webhook() must not wait"),
    }
}

#[test]
fn lifecycle_sync_round_trips() {
    let a = LifecycleChange::Sync {
        stream: "google_calendar_event".into(),
    };
    assert_eq!(a.clone(), a);
    assert_ne!(
        a,
        LifecycleChange::Sync {
            stream: "other".into()
        }
    );
    assert!(format!("{a:?}").contains("google_calendar_event"));
}

#[test]
fn oauth_start_dto_schema() {
    use wrapt_integrations_api::dto::OAuthStart;
    let start = OAuthStart {
        authorize_url: "https://accounts.example/auth?state=x".into(),
        expires_at: ts("2026-10-27T10:10:00Z"),
    };
    let v = serde_json::to_value(&start).unwrap();
    assert_eq!(v["authorize_url"], "https://accounts.example/auth?state=x");
    assert_eq!(v["expires_at"], "2026-10-27T10:10:00Z");
    let schema = serde_json::to_string(&schemars::schema_for!(OAuthStart)).unwrap();
    assert!(schema.contains("authorize_url") && schema.contains("expires_at"));
}

#[test]
fn error_codes_provider_not_configured_and_oauth_required() {
    assert_eq!(
        IntegrationsError::ProviderNotConfigured.code(),
        "provider_not_configured"
    );
    assert_eq!(
        IntegrationsError::ProviderNotConfigured.error_code(),
        ErrorCode::Conflict
    );
    assert_eq!(IntegrationsError::OauthRequired.code(), "oauth_required");
    assert_eq!(
        IntegrationsError::OauthRequired.error_code(),
        ErrorCode::ValidationFailed
    );
}

fn meet_payload() -> GoogleMeetRecordingSyncedV1 {
    GoogleMeetRecordingSyncedV1 {
        connection_id: Uuid::nil(),
        owner_user_id: Uuid::nil(),
        recording: GoogleMeetRecording {
            name: "conferenceRecords/cr-1/recordings/rec-1".into(),
            conference_record: "conferenceRecords/cr-1".into(),
            space: "spaces/sp-1".into(),
            meeting_code: Some("abc-mnop-xyz".into()),
            conference_start: ts("2026-10-26T09:00:00Z"),
            conference_end: ts("2026-10-26T09:45:00Z"),
            start: ts("2026-10-26T09:01:00Z"),
            end: ts("2026-10-26T09:44:00.250Z"),
            drive_file_id: "drive-file-1".into(),
        },
    }
}

#[test]
fn google_meet_recording_synced_v1_schema() {
    let schema = schemars::schema_for!(GoogleMeetRecordingSyncedV1);
    insta::assert_json_snapshot!("google_meet_recording_synced_v1", schema);
}

#[test]
fn google_meet_recording_item_subject_version_and_event() {
    let item = NormalizedItem::google_meet_recording(meet_payload(), "110000000000000000001");
    assert_eq!(
        item.subject_key,
        "google:110000000000000000001:meet_recording:rec-1"
    );
    assert_eq!(
        item.version,
        ts("2026-10-26T09:44:00.250Z").as_jiff().as_millisecond()
    );
    assert_eq!(
        item.event_type(),
        "integrations.google_meet_recording.synced"
    );
    let json = item.payload_json().unwrap();
    assert_eq!(json["recording"]["drive_file_id"], "drive-file-1");
}

#[test]
fn event_payload_under_64_kb() {
    let item = NormalizedItem::google_meet_recording(meet_payload(), "110000000000000000001");
    let bytes = serde_json::to_vec(&item.payload_json().unwrap()).unwrap();
    assert!(bytes.len() < 64 * 1024, "{} bytes", bytes.len());
    assert!(
        bytes.len() < 1024,
        "the payload is small: {} bytes",
        bytes.len()
    );
}

fn zoom_payload() -> ZoomRecordingSyncedV1 {
    ZoomRecordingSyncedV1 {
        connection_id: Uuid::nil(),
        meeting_uuid: "/abc//def==".into(),
        meeting_id: 81_234_567_890,
        start_time: ts("2026-10-26T09:00:00Z"),
        files: vec![ZoomRecordingFileV1 {
            id: "file-1".into(),
            recording_type: Some("shared_screen_with_speaker_view".into()),
            file_type: "MP4".into(),
            file_extension: Some("MP4".into()),
            file_size: 4096,
            recording_start: Some(ts("2026-10-26T09:01:00Z")),
            recording_end: Some(ts("2026-10-26T09:44:00.250Z")),
        }],
    }
}

#[test]
fn zoom_recording_synced_v1_schema() {
    let schema = schemars::schema_for!(ZoomRecordingSyncedV1);
    insta::assert_json_snapshot!("zoom_recording_synced_v1", schema);
}

#[test]
fn zoom_recording_item_subject_version_and_event() {
    let end = ts("2026-10-26T09:44:00.250Z");
    let item = NormalizedItem::zoom_recording(zoom_payload(), "acct-1", end, 2);
    assert_eq!(item.subject_key, "zoom:acct-1:recording:/abc//def==");
    assert_eq!(item.version, end.as_jiff().as_millisecond() * 1000 + 2);
    assert_eq!(item.event_type(), "integrations.zoom_recording.synced");
    let later = NormalizedItem::zoom_recording(zoom_payload(), "acct-1", end, 3);
    assert!(
        later.version > item.version,
        "a completed file raises the version"
    );
    let json = item.payload_json().unwrap();
    assert_eq!(json["meeting_id"], 81_234_567_890_i64);
    assert_eq!(json["files"][0]["file_type"], "MP4");
}

#[test]
fn zoom_event_payload_carries_no_topic_host_email_or_url() {
    let item =
        NormalizedItem::zoom_recording(zoom_payload(), "acct-1", ts("2026-10-26T09:44:00Z"), 1);
    let json = item.payload_json().unwrap();
    let text = json.to_string();
    for forbidden in ["topic", "host", "email", "download", "password", "url"] {
        assert!(!text.contains(forbidden), "{forbidden} in {text}");
    }
    assert!(text.len() < 1024);
}

#[test]
fn email_state_wire_shape_and_precedence() {
    assert_eq!(
        GMAIL_SEND_SCOPE,
        "https://www.googleapis.com/auth/gmail.send"
    );
    for (state, wire) in [
        (EmailState::Enabled, "enabled"),
        (EmailState::NotEnabled, "not_enabled"),
        (EmailState::ReconnectNeeded, "reconnect_needed"),
    ] {
        assert_eq!(
            serde_json::to_value(ConnectionEmail { state }).unwrap(),
            json!({"state": wire})
        );
    }
    let scopes = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    // reconnect_needed wins over a stored gmail.send; then enabled; else not_enabled.
    assert_eq!(
        EmailState::of(Status::NeedsReauth, &scopes(&[GMAIL_SEND_SCOPE])),
        EmailState::ReconnectNeeded
    );
    assert_eq!(
        EmailState::of(Status::Active, &scopes(&["openid", GMAIL_SEND_SCOPE])),
        EmailState::Enabled
    );
    assert_eq!(
        EmailState::of(Status::Active, &scopes(&["openid"])),
        EmailState::NotEnabled
    );
    assert_eq!(
        EmailState::of(Status::NeedsReauth, &scopes(&["openid"])),
        EmailState::ReconnectNeeded
    );
}

#[test]
fn oauth_option_errors_are_validation_codes() {
    assert_eq!(
        IntegrationsError::InvalidReturnTo.code(),
        "return_to_invalid"
    );
    assert_eq!(
        IntegrationsError::InvalidReturnTo.error_code(),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        IntegrationsError::UnsupportedFeature.code(),
        "unsupported_feature"
    );
    assert_eq!(
        IntegrationsError::UnsupportedFeature.error_code(),
        ErrorCode::ValidationFailed
    );
}

#[test]
fn descriptor_mark_and_logo_are_omitted_when_absent() {
    let mut d = descriptor();
    let v = serde_json::to_value(&d).unwrap();
    assert!(v.get("mark").is_none() && v.get("logo").is_none());
    d.mark = Some("GH".to_owned());
    d.logo = Some("app".to_owned());
    let v = serde_json::to_value(&d).unwrap();
    assert_eq!(
        (v["mark"].as_str(), v["logo"].as_str()),
        (Some("GH"), Some("app"))
    );
    assert_eq!(serde_json::from_value::<Descriptor>(v).unwrap(), d);
}

mod ads {
    use super::*;
    use wrapt_core::time::Date;
    use wrapt_integrations_api::ads::{
        AdAccountFactV1, AdImportHandle, AdObjectKind, AdReachWindowV1, AdReportDayV1,
        AdReportRunV1, AdRunKind, AdRunOutcome,
    };

    fn d(s: &str) -> Date {
        s.parse().unwrap()
    }

    fn day() -> AdReportDayV1 {
        AdReportDayV1 {
            platform: "meta".into(),
            ad_account_id: "act_1001".into(),
            object_kind: AdObjectKind::Adset,
            object_id: "9001".into(),
            object_name: "Spring launch".into(),
            parent_object_id: Some("9000".into()),
            date: d("2026-11-20"),
            amount_minor: 12_345,
            currency: "USD".into(),
            impressions: 1000,
            clicks: 42,
            utm_values: vec!["spring-launch".into()],
            run_id: Uuid::nil(),
        }
    }

    fn run() -> AdReportRunV1 {
        AdReportRunV1 {
            run_id: Uuid::nil(),
            kind: AdRunKind::Report,
            platform: "meta".into(),
            connection_id: Uuid::nil(),
            ad_account_id: Some("act_1001".into()),
            window_from: Some(d("2026-11-01")),
            window_to: Some(d("2026-11-28")),
            outcome: AdRunOutcome::Ok,
            complete: true,
            access_confirmed: true,
            object_ids: vec!["9001".into()],
            levels: vec![AdObjectKind::Campaign],
            currency: Some("USD".into()),
            timezone: Some("America/New_York".into()),
            reach: vec![AdReachWindowV1 {
                object_id: "9001".into(),
                from: d("2026-11-01"),
                to: d("2026-11-28"),
                reach: 700,
                approximate: false,
            }],
            accounts: vec![],
            token_expires_at: None,
        }
    }

    #[test]
    fn day_round_trips() {
        let v = serde_json::to_value(day()).unwrap();
        assert_eq!(v["date"], "2026-11-20");
        assert_eq!(v["object_kind"], "adset");
        let back: AdReportDayV1 = serde_json::from_value(v).unwrap();
        assert_eq!(back, day());
    }

    #[test]
    fn run_round_trips_with_discovery_facts() {
        let mut r = run();
        r.kind = AdRunKind::Discovery;
        r.ad_account_id = None;
        r.outcome = AdRunOutcome::NeedsSetup;
        r.accounts = vec![AdAccountFactV1 {
            platform_account_id: "act_1001".into(),
            name: "Example account".into(),
            currency: "USD".into(),
            timezone: "America/New_York".into(),
            status: "active".into(),
        }];
        r.token_expires_at = Some(ts("2026-12-20T00:00:00Z"));
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["kind"], "discovery");
        assert_eq!(v["outcome"], "needs_setup");
        let back: AdReportRunV1 = serde_json::from_value(v).unwrap();
        assert_eq!(back, r);
        let plain = serde_json::to_value(run()).unwrap();
        assert!(plain.get("token_expires_at").is_none());
    }

    #[test]
    fn day_item_subject_version_and_event() {
        let item = NormalizedItem::ad_report_day(day(), 1_700_000_000_000);
        assert_eq!(item.subject_key, "meta:act_1001:9001:2026-11-20");
        assert_eq!(item.version, 1_700_000_000_000);
        assert_eq!(item.event_type(), "integrations.ad_report_day.synced");
        assert_eq!(item.payload_json().unwrap()["amount_minor"], 12_345);
    }

    #[test]
    fn run_item_subjects_and_event() {
        let item = NormalizedItem::ad_report_run(run(), 5);
        assert_eq!(
            item.subject_key,
            format!("meta:act_1001:run:{}", Uuid::nil())
        );
        assert_eq!(item.event_type(), "integrations.ad_report_run.completed");
        let mut disc = run();
        disc.kind = AdRunKind::Discovery;
        disc.ad_account_id = None;
        let item = NormalizedItem::ad_report_run(disc, 5);
        assert_eq!(
            item.subject_key,
            format!("meta:{}:discovery:{}", Uuid::nil(), Uuid::nil())
        );
    }

    // CM6a fix B1: an ad item is bound to the platform account it is about, so the core stamps it
    // with the projects that bind that account (`<platform>_ad_account`, ADR-0112).
    #[test]
    fn ad_items_are_bound_to_their_platform_account() {
        let bound = |i: &NormalizedItem| i.binding.clone();
        let want = Some(("meta_ad_account".to_owned(), "act_1001".to_owned()));
        assert_eq!(bound(&NormalizedItem::ad_report_day(day(), 1)), want);
        assert_eq!(bound(&NormalizedItem::ad_report_run(run(), 1)), want);
        // A discovery item of exactly one account is bound to that account; none or several
        // leave it unbound (the connector sends one item per account).
        let fact = |id: &str| AdAccountFactV1 {
            platform_account_id: id.into(),
            name: "Example account".into(),
            currency: "USD".into(),
            timezone: "UTC".into(),
            status: "active".into(),
        };
        let mut disc = run();
        disc.kind = AdRunKind::Discovery;
        disc.ad_account_id = None;
        disc.accounts = vec![fact("act_2002")];
        assert_eq!(
            bound(&NormalizedItem::ad_report_run(disc.clone(), 1)),
            Some(("meta_ad_account".to_owned(), "act_2002".to_owned()))
        );
        disc.accounts = vec![fact("act_2002"), fact("act_2003")];
        assert_eq!(bound(&NormalizedItem::ad_report_run(disc.clone(), 1)), None);
        disc.accounts.clear();
        assert_eq!(bound(&NormalizedItem::ad_report_run(disc, 1)), None);
    }

    #[test]
    fn schemas() {
        insta::assert_json_snapshot!("ad_report_day_v1", schemars::schema_for!(AdReportDayV1));
        insta::assert_json_snapshot!("ad_report_run_v1", schemars::schema_for!(AdReportRunV1));
    }

    #[test]
    fn unbound_handle_wants_nothing() {
        let h = AdImportHandle::new();
        assert!(!h.is_bound());
        assert!(format!("{h:?}").contains("bound: false"));
    }
}

// ---------------------------------------------------------------------------------------------
// Issued-token tracking (ADR-0057 control 6)

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut cx = Context::from_waker(Waker::noop());
    let mut future = std::pin::pin!(future);
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("a default method does not wait"),
    }
}

fn test_cx() -> wrapt_core::Ctx {
    let clock: std::sync::Arc<dyn wrapt_core::time::Clock> = std::sync::Arc::new(
        wrapt_core::time::ManualClock::new(ts("2026-12-01T10:00:00Z")),
    );
    wrapt_core::Ctx::system("test", clock)
}

fn new_tracked_token() -> NewTrackedToken {
    NewTrackedToken {
        connection: ConnectionId::new(),
        holder: "TH-7".into(),
        account: "42".into(),
        resources: vec!["acme-example/api".into()],
        permissions: std::collections::BTreeMap::from([(
            "contents".to_owned(),
            "write".to_owned(),
        )]),
        restricted: true,
        expires_at: ts("2026-12-01T11:00:00Z"),
        token: SecretString::from("ghs_fictional_tracked"),
    }
}

#[test]
fn new_tracked_token_and_pending_outcome_never_show_a_token() {
    let shown = format!("{:?}", new_tracked_token());
    assert!(!shown.contains("ghs_fictional_tracked"));
    assert!(shown.contains("[redacted]") && shown.contains("TH-7"));
    let pending = RepoTokenOutcome::RevocationPending;
    assert_eq!(format!("{pending:?}"), "RevocationPending");
    assert_eq!(pending.clone(), pending);
    assert_ne!(pending, RepoTokenOutcome::NotConfigured);
}

#[test]
fn revoke_reason_and_tracked_state_wire_strings_round_trip() {
    for (reason, text) in [
        (RevokeReason::ClassGained, "class_gained"),
        (RevokeReason::ThreadEnded, "thread_ended"),
        (RevokeReason::RepositoryPublic, "repository_public"),
    ] {
        assert_eq!(reason.as_str(), text);
        assert_eq!(RevokeReason::parse(text), Some(reason));
    }
    assert_eq!(RevokeReason::parse("other"), None);
    for (state, text) in [
        (TrackedTokenState::Live, "live"),
        (TrackedTokenState::Revoking, "revoking"),
        (TrackedTokenState::Revoked, "revoked"),
        (TrackedTokenState::Expired, "expired"),
    ] {
        assert_eq!(state.as_str(), text);
        assert_eq!(TrackedTokenState::parse(text), Some(state));
    }
    assert_eq!(TrackedTokenState::parse("gone"), None);
}

struct OnlyMints;

#[async_trait::async_trait]
impl GithubRepoAccess for OnlyMints {
    async fn thread_token(
        &self,
        _cx: &wrapt_core::Ctx,
        _req: &RepoTokenRequest,
    ) -> Result<RepoTokenOutcome, IntegrationsError> {
        Ok(RepoTokenOutcome::NotConfigured)
    }
}

#[test]
fn github_repo_access_defaults_track_nothing() {
    let cx = test_cx();
    assert!(block_on(OnlyMints.thread_tokens(&cx)).unwrap().is_empty());
    let req = RevokeThreadTokens {
        purpose: "TH-7".into(),
        only_unrestricted: false,
        reason: RevokeReason::ThreadEnded,
    };
    assert_eq!(
        block_on(OnlyMints.revoke_thread_tokens(&cx, &req)).unwrap(),
        RevocationSummary::default()
    );
}

struct BareHost;

#[async_trait::async_trait]
impl Host for BareHost {
    async fn conn_ctx(
        &self,
        _cx: &wrapt_core::Ctx,
        _provider: &str,
        _selector: ConnSelector,
    ) -> Result<Option<ConnCtx>, IntegrationsError> {
        Ok(None)
    }
    async fn active_connections(
        &self,
        _cx: &wrapt_core::Ctx,
        _provider: &str,
    ) -> Result<Vec<ConnectionInfo>, IntegrationsError> {
        Ok(Vec::new())
    }
    async fn update_metadata(
        &self,
        _cx: &wrapt_core::Ctx,
        _id: ConnectionId,
        _metadata: serde_json::Value,
    ) -> Result<(), IntegrationsError> {
        Ok(())
    }
}

#[test]
fn host_defaults_fail_closed_without_a_store() {
    let cx = test_cx();
    assert_eq!(
        block_on(BareHost.record_tracked_token(&cx, "github", new_tracked_token())).unwrap_err(),
        IntegrationsError::Unavailable
    );
    let query = TrackedTokenQuery::provider("github");
    assert!(
        block_on(BareHost.tracked_tokens(&cx, &query))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        block_on(BareHost.revoke_tracked_tokens(&cx, &[Uuid::nil()], RevokeReason::ThreadEnded))
            .unwrap_err(),
        IntegrationsError::Unavailable
    );
}

#[test]
fn pull_request_head_repo_is_additive() {
    let pr = GithubPullRequestSyncedV1 {
        head_repo: Some(GithubHeadRepository {
            id: 99,
            full_name: "fork-owner-example/widgets".into(),
        }),
        ..pull_request()
    };
    let v = serde_json::to_value(&pr).unwrap();
    assert_eq!(
        v["head_repo"],
        json!({"id": 99, "full_name": "fork-owner-example/widgets"})
    );
    assert_eq!(
        serde_json::from_value::<GithubPullRequestSyncedV1>(v).unwrap(),
        pr
    );
    // An event written before the field existed has no key: it reads as `None`.
    let mut old = serde_json::to_value(pull_request()).unwrap();
    old.as_object_mut().unwrap().remove("head_repo");
    let read = serde_json::from_value::<GithubPullRequestSyncedV1>(old).unwrap();
    assert_eq!(read.head_repo, None);
    // The schema lists the field, but never as required.
    let schema = serde_json::to_value(schemars::schema_for!(GithubPullRequestSyncedV1)).unwrap();
    assert!(schema["properties"]["head_repo"].is_object());
    let required = schema["required"].as_array().unwrap();
    assert!(!required.iter().any(|r| r == "head_repo"));
}
