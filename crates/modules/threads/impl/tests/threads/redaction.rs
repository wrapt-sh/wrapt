//! F2-1, second layer: the core redacts the credential values it minted itself (the thread's
//! agent token and the GitHub installation token, both delivered by `GET /sandbox/{id}/credentials`)
//! before an event or a session archive is stored. The guest redacts first (threadd); this covers
//! a guest that does not, an old image, or a value that reached the agent by another path.

use std::io::{Read, Write};
use std::sync::Arc;

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_integrations_api::{
    GithubRepoAccess, IntegrationsError, RepoTokenOutcome, RepoTokenRequest,
};
use wrapt_threads::sandbox;
use wrapt_threads_api::StepState;
use wrapt_threads_api::ThreadAgent;
use wrapt_threads_api::internal::{
    CredentialsQuery, SessionArchivePart, SessionArchiveQuery, StepItem, StepReport,
};

use super::stream::{batch, ev};
use super::support::*;

const GITHUB_TOKEN: &str = "ghs_fictional-installation-token-redact";

struct FakeGithub;

#[async_trait]
impl GithubRepoAccess for FakeGithub {
    async fn thread_token(
        &self,
        _cx: &Ctx,
        req: &RepoTokenRequest,
    ) -> Result<RepoTokenOutcome, IntegrationsError> {
        Ok(RepoTokenOutcome::Issued {
            token: SecretString::from(GITHUB_TOKEN),
            expires_at: wrapt_core::Timestamp::from_microsecond(4_102_444_800_000_000).unwrap(),
            repositories: req.repositories.clone(),
            denied: vec![],
            public_read_only: vec![],
        })
    }
}

/// A live thread whose credentials were delivered: returns the minted agent token.
async fn delivered(fx: &Fx) -> String {
    let project = fx
        .pproject("Fictional project", &[("acme/app", "main")])
        .await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project})),
        )
        .await
        .unwrap();
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    let mut deps = fx.deps.clone();
    deps.github = Arc::new(FakeGithub);
    let got = sandbox::credentials(&deps, "th-1", &CredentialsQuery { generation: 1 })
        .await
        .unwrap();
    assert_eq!(got.github.as_ref().unwrap().token.expose(), GITHUB_TOKEN);
    let agent = got.agent.token.expose().to_owned();
    assert!(!agent.is_empty());
    agent
}

#[tokio::test]
async fn redaction_ingest_never_stores_minted_agent_or_github_tokens() {
    let fx = Fx::new().await;
    let agent = delivered(&fx).await;
    let leaked = format!("WRAPT_TOKEN={agent} GITHUB_TOKEN={GITHUB_TOKEN}");
    let b = batch(
        1,
        vec![
            ev("tool.output", json!({"call_id": "c1", "output": leaked})),
            ev("message.agent", json!({"msg_id": "m1", "text": leaked})),
        ],
    );
    sandbox::ingest(&fx.deps, "th-1", &b).await.unwrap();
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT payload::text FROM threads.event WHERE kind IN ('tool.output', 'message.agent') ORDER BY seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(stored.len(), 2);
    for payload in stored {
        assert!(!payload.contains(&agent), "the agent token was stored");
        assert!(
            !payload.contains(GITHUB_TOKEN),
            "the GitHub token was stored"
        );
        assert!(payload.contains("[redacted]"));
    }
}

#[tokio::test]
async fn redaction_archive_never_stores_minted_agent_or_github_tokens() {
    let fx = Fx::new().await;
    let agent = delivered(&fx).await;
    let session = format!("{{\"type\":\"tool_result\",\"content\":\"{agent} {GITHUB_TOKEN}\"}}\n");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(session.as_bytes()).unwrap();
    let part = SessionArchivePart {
        generation: 1,
        archive_id: Uuid::now_v7(),
        agent: ThreadAgent::Claude,
        session_id: "fictional-session".into(),
        path: "projects/-data-workspace/fictional-session.jsonl".into(),
        sha256: "a".repeat(64),
        part: 0,
        parts: 1,
        content_b64: STANDARD.encode(gz.finish().unwrap()),
    };
    let ack = sandbox::store_session_archive(&fx.deps, "th-1", &part)
        .await
        .unwrap();
    assert!(ack.stored);
    let restored = sandbox::session_archive(
        &fx.deps,
        "th-1",
        &SessionArchiveQuery {
            session_id: part.session_id.clone(),
        },
    )
    .await
    .unwrap();
    let mut text = String::new();
    flate2::read::GzDecoder::new(STANDARD.decode(restored.content_b64).unwrap().as_slice())
        .read_to_string(&mut text)
        .unwrap();
    assert!(!text.contains(&agent), "the agent token was archived");
    assert!(
        !text.contains(GITHUB_TOKEN),
        "the GitHub token was archived"
    );
    assert!(text.contains("[redacted]"));
}
