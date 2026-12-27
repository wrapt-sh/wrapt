//! Webhooks (D17): signature verification, the `ping` handshake, and handling stored
//! deliveries by re-fetching the provider's state.

use std::collections::BTreeMap;

use async_trait::async_trait;
use bytes::Bytes;
use hmac::{Hmac, Mac};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use uuid::Uuid;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::RevokeReason;
use wrapt_integrations_api::dto::Status;
use wrapt_integrations_api::events::{BranchAction, Origin};
use wrapt_integrations_api::sdk::{
    ConnCtx, ConnectorError, Delivery, Handled, HandshakeReply, LifecycleChange, NormalizedItem,
    RawRequest, StoredDelivery, TrackedTokenQuery, TrackedTokenState, Verified, VerifyError,
    WebhookSource,
};

use crate::access::unsafe_restricted_ids;
use crate::connector::{GithubConnector, system_ctx};
use crate::model::{
    ApiBranch, ApiPull, Provenance, RepoMeta, branch_payload, check_suite_payload, find_by_name,
    installation_of, pull_payload, repos_of,
};

const SIGNATURE: &str = "x-hub-signature-256";
const EVENT: &str = "x-github-event";
const DELIVERY: &str = "x-github-delivery";

/// `sha256=<hex HMAC-SHA256(secret, body)>`, the value of `X-Hub-Signature-256`.
#[must_use]
pub fn signature_header(secret: &[u8], body: &[u8]) -> String {
    // HMAC accepts keys of any length: `new_from_slice` cannot fail.
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else {
        return String::new();
    };
    mac.update(body);
    let mut out = String::from("sha256=");
    for byte in mac.finalize().into_bytes() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn header<'a>(req: &'a RawRequest, name: &'static str) -> Result<&'a str, VerifyError> {
    req.headers
        .get(name)
        .ok_or(VerifyError::MissingHeader(name))?
        .to_str()
        .map_err(|_| VerifyError::Malformed(format!("header `{name}` is not text")))
}

fn id_string(v: &Value) -> Option<String> {
    v.as_u64().map(|n| n.to_string())
}

/// The ordering key's second part (D17).
fn resource_id(event: &str, payload: &Value) -> Result<String, VerifyError> {
    let repo = payload.pointer("/repository/id").and_then(id_string);
    let installation = payload.pointer("/installation/id").and_then(id_string);
    let malformed = |what: &str| VerifyError::Malformed(format!("`{event}` event without {what}"));
    Ok(match event {
        "pull_request" => {
            let number = payload
                .get("number")
                .or_else(|| payload.pointer("/pull_request/number"))
                .and_then(id_string)
                .ok_or_else(|| malformed("a number"))?;
            format!(
                "{}:pr:{number}",
                repo.ok_or_else(|| malformed("a repository"))?
            )
        }
        "check_suite" => {
            let sha = payload
                .pointer("/check_suite/head_sha")
                .and_then(Value::as_str)
                .ok_or_else(|| malformed("a head SHA"))?;
            format!(
                "{}:sha:{sha}",
                repo.ok_or_else(|| malformed("a repository"))?
            )
        }
        "create" | "delete" => {
            let name = payload
                .get("ref")
                .and_then(Value::as_str)
                .ok_or_else(|| malformed("a ref"))?;
            let kind = if payload.get("ref_type").and_then(Value::as_str) == Some("branch") {
                "branch"
            } else {
                "tag"
            };
            format!(
                "{}:{kind}:{name}",
                repo.ok_or_else(|| malformed("a repository"))?
            )
        }
        "installation" | "installation_repositories" => {
            format!(
                "installation:{}",
                installation.ok_or_else(|| malformed("an installation"))?
            )
        }
        other => match (repo, installation) {
            (Some(repo), _) => format!("{repo}:{other}"),
            (None, Some(installation)) => format!("installation:{installation}"),
            (None, None) => format!("event:{other}"),
        },
    })
}

#[async_trait]
impl WebhookSource for GithubConnector {
    fn verify(&self, req: &RawRequest, secrets: &[SecretString]) -> Result<Verified, VerifyError> {
        let provided = header(req, SIGNATURE)?;
        let event = header(req, EVENT)?;
        let delivery = header(req, DELIVERY)?;
        // Every secret is checked, none exits early (rotation keeps old ones active).
        let mut matched = 0_u8;
        for secret in secrets {
            let expected = signature_header(secret.expose_secret().as_bytes(), &req.body);
            matched |= expected.as_bytes().ct_eq(provided.as_bytes()).unwrap_u8();
        }
        if matched != 1 {
            return Err(VerifyError::BadSignature);
        }
        let payload: Value = serde_json::from_slice(&req.body)
            .map_err(|e| VerifyError::Malformed(format!("the body is not JSON: {e}")))?;
        if event == "ping" {
            return Ok(Verified::Handshake(HandshakeReply {
                status: 200,
                content_type: "application/json".to_owned(),
                body: Bytes::from_static(br#"{"status":"pong"}"#),
            }));
        }
        let event_type = match payload.get("action").and_then(Value::as_str) {
            Some(action) => format!("{event}.{action}"),
            None => event.to_owned(),
        };
        let mut headers = BTreeMap::new();
        headers.insert(EVENT.to_owned(), event.to_owned());
        headers.insert(DELIVERY.to_owned(), delivery.to_owned());
        Ok(Verified::Delivery(Delivery {
            dedupe_key: delivery.to_owned(),
            event_type,
            resource_id: resource_id(event, &payload)?,
            account_id: payload.pointer("/installation/id").and_then(id_string),
            headers,
            payload,
        }))
    }

    async fn handle(&self, cx: &ConnCtx, d: &StoredDelivery) -> Result<Handled, ConnectorError> {
        let (event, action) = d
            .event_type
            .split_once('.')
            .unwrap_or((d.event_type.as_str(), ""));
        match event {
            "pull_request" => self.handle_pull_request(cx, d, action).await,
            "check_suite" => self.handle_check_suite(cx, d).await,
            "create" | "delete" => self.handle_branch(cx, d, event).await,
            "installation" | "installation_repositories"
                if !is_own_installation(cx, &d.payload) =>
            {
                Ok(Handled::Ignored("other_installation"))
            }
            "repository" if !is_own_installation(cx, &d.payload) => {
                Ok(Handled::Ignored("other_installation"))
            }
            "repository" => self.handle_repository(cx, d, action).await,
            "installation" => Ok(handle_installation(action)),
            "installation_repositories" => self.handle_repositories(cx, d).await,
            _ => Ok(Handled::Ignored("unsupported_event")),
        }
    }
}

/// The repository of a delivery among the connection's.
fn repo_of_delivery(cx: &ConnCtx, payload: &Value) -> Option<RepoMeta> {
    let repos = repos_of(&cx.connection);
    let by_id = payload.pointer("/repository/id").and_then(Value::as_u64);
    by_id
        .and_then(|id| repos.iter().find(|r| r.id == id).cloned())
        .or_else(|| {
            payload
                .pointer("/repository/full_name")
                .and_then(Value::as_str)
                .and_then(|n| find_by_name(&repos, n).cloned())
        })
}

fn sender(payload: &Value) -> Option<String> {
    payload
        .pointer("/sender/login")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn owner_and_name(repo: &RepoMeta) -> Option<(&str, &str)> {
    repo.full_name.split_once('/')
}

impl GithubConnector {
    async fn handle_pull_request(
        &self,
        cx: &ConnCtx,
        d: &StoredDelivery,
        action: &str,
    ) -> Result<Handled, ConnectorError> {
        let Some(repo) = repo_of_delivery(cx, &d.payload) else {
            return Ok(Handled::Ignored("unknown_repository"));
        };
        let Some(number) = d
            .payload
            .get("number")
            .or_else(|| d.payload.pointer("/pull_request/number"))
            .and_then(Value::as_u64)
        else {
            return Ok(Handled::Ignored("malformed"));
        };
        let Some((owner, name)) = owner_and_name(&repo) else {
            return Ok(Handled::Ignored("unknown_repository"));
        };
        let installation = self.installation_id(cx)?;
        // The provider is the truth: the payload may be stale or out of order.
        let pull: ApiPull = match self
            .get(
                cx,
                &["repos", owner, name, "pulls", &number.to_string()],
                &[],
            )
            .await
        {
            Ok(reply) => reply.json()?,
            Err(ConnectorError::NotFound) => return Ok(Handled::Ignored("not_found")),
            Err(other) => return Err(other),
        };
        let payload = pull_payload(
            &cx.connection,
            installation,
            &repo,
            pull,
            Provenance {
                origin: Origin::Webhook,
                action: (!action.is_empty()).then(|| action.to_owned()),
                delivery_id: Some(d.dedupe_key.clone()),
                sender_login: sender(&d.payload),
            },
        );
        let full_name = payload.repository.full_name.clone();
        Ok(Handled::Items(vec![
            NormalizedItem::github_pull_request(payload).with_binding("github_repo", &full_name),
        ]))
    }

    /// A check suite changed. GitHub sends this App only the `completed` action for other Apps'
    /// suites, so the delivery alone would hide a suite still running on the same commit: every
    /// suite of the commit is re-read, and the provider's values win over the payload's.
    async fn handle_check_suite(
        &self,
        cx: &ConnCtx,
        d: &StoredDelivery,
    ) -> Result<Handled, ConnectorError> {
        let Some(repo) = repo_of_delivery(cx, &d.payload) else {
            return Ok(Handled::Ignored("unknown_repository"));
        };
        let (Some(sha), Some((owner, name))) = (
            d.payload
                .pointer("/check_suite/head_sha")
                .and_then(Value::as_str),
            owner_and_name(&repo),
        ) else {
            return Ok(Handled::Ignored("malformed"));
        };
        let installation = self.installation_id(cx)?;
        let Some(suites) = self.commit_check_suites(cx, owner, name, sha).await? else {
            return Ok(Handled::Ignored("not_found"));
        };
        let items = suites
            .into_iter()
            .map(|suite| {
                let payload = check_suite_payload(
                    &cx.connection,
                    installation,
                    &repo,
                    suite,
                    Origin::Webhook,
                    Some(d.dedupe_key.clone()),
                    cx.now,
                );
                let full_name = payload.repository.full_name.clone();
                NormalizedItem::github_check_suite(payload).with_binding("github_repo", &full_name)
            })
            .collect();
        Ok(Handled::Items(items))
    }

    async fn handle_branch(
        &self,
        cx: &ConnCtx,
        d: &StoredDelivery,
        event: &str,
    ) -> Result<Handled, ConnectorError> {
        let ref_type = d.payload.get("ref_type").and_then(Value::as_str);
        if ref_type != Some("branch") {
            return Ok(Handled::Ignored("tag"));
        }
        let Some(repo) = repo_of_delivery(cx, &d.payload) else {
            return Ok(Handled::Ignored("unknown_repository"));
        };
        let (Some(branch), Some((owner, name))) = (
            d.payload.get("ref").and_then(Value::as_str),
            owner_and_name(&repo),
        ) else {
            return Ok(Handled::Ignored("malformed"));
        };
        let installation = self.installation_id(cx)?;
        // The delivery says what happened; the branch's existence now is what is true.
        let head_sha = match self
            .get(cx, &["repos", owner, name, "branches", branch], &[])
            .await
        {
            Ok(reply) => Some(reply.json::<ApiBranch>()?.head_sha()),
            Err(ConnectorError::NotFound) => None,
            Err(other) => return Err(other),
        };
        let payload = branch_payload(
            &cx.connection,
            installation,
            &repo,
            branch,
            head_sha,
            Some(if event == "create" {
                BranchAction::Created
            } else {
                BranchAction::Deleted
            }),
            Provenance {
                origin: Origin::Webhook,
                action: None,
                delivery_id: Some(d.dedupe_key.clone()),
                sender_login: sender(&d.payload),
            },
        );
        let full_name = payload.repository.full_name.clone();
        Ok(Handled::Items(vec![
            NormalizedItem::github_branch(payload, cx.now.as_jiff().as_millisecond())
                .with_binding("github_repo", &full_name),
        ]))
    }

    /// `repository.publicized`: the restricted tokens covering the repository are revoked (the
    /// event says it is public now, whatever the listing says), then the list is refreshed.
    async fn handle_repository(
        &self,
        cx: &ConnCtx,
        d: &StoredDelivery,
        action: &str,
    ) -> Result<Handled, ConnectorError> {
        if action != "publicized" {
            return Ok(Handled::Ignored("repository_event"));
        }
        let Some(full_name) = d
            .payload
            .pointer("/repository/full_name")
            .and_then(Value::as_str)
        else {
            return Ok(Handled::Ignored("malformed"));
        };
        if let Some(host) = self.host.get() {
            let sys = system_ctx(cx.now);
            let unavailable = |error: IntegrationsError| {
                ConnectorError::Transient(format!("revoking the covering tokens failed: {error}"))
            };
            let live = host
                .tracked_tokens(
                    &sys,
                    &TrackedTokenQuery {
                        connection: Some(cx.connection.id),
                        resource: Some(full_name.to_owned()),
                        restricted: Some(true),
                        states: vec![TrackedTokenState::Live],
                        ..TrackedTokenQuery::provider("github")
                    },
                )
                .await
                .map_err(unavailable)?;
            if !live.is_empty() {
                let ids: Vec<Uuid> = live.iter().map(|t| t.id).collect();
                host.revoke_tracked_tokens(&sys, &ids, RevokeReason::RepositoryPublic)
                    .await
                    .map_err(unavailable)?;
            }
        }
        let handled = self.handle_repositories(cx, d).await?;
        // The fresh list shows renamed, transferred or removed repositories as missing: the
        // restricted tokens recorded under their old names are unsafe too.
        if let (Some(host), Handled::Lifecycle(changes)) = (self.host.get(), &handled) {
            let repos: Vec<RepoMeta> = changes
                .iter()
                .find_map(|c| match c {
                    LifecycleChange::Metadata(m) => m.get("repositories").cloned(),
                    _ => None,
                })
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let sys = system_ctx(cx.now);
            let unavailable = |error: IntegrationsError| {
                ConnectorError::Transient(format!("revoking the covering tokens failed: {error}"))
            };
            let live = host
                .tracked_tokens(
                    &sys,
                    &TrackedTokenQuery {
                        connection: Some(cx.connection.id),
                        restricted: Some(true),
                        states: vec![TrackedTokenState::Live],
                        ..TrackedTokenQuery::provider("github")
                    },
                )
                .await
                .map_err(unavailable)?;
            let stale = unsafe_restricted_ids(&repos, &live);
            if !stale.is_empty() {
                host.revoke_tracked_tokens(&sys, &stale, RevokeReason::RepositoryPublic)
                    .await
                    .map_err(unavailable)?;
            }
        }
        Ok(handled)
    }

    async fn handle_repositories(
        &self,
        cx: &ConnCtx,
        d: &StoredDelivery,
    ) -> Result<Handled, ConnectorError> {
        let installation = self.installation_id(cx)?;
        let token = cx.tokens.access_token().await?;
        let repos = match self
            .list_repositories(&*cx.gate, installation, &token, cx.now)
            .await
        {
            Err(ConnectorError::Unauthorized) => {
                cx.tokens.rejected(&token).await;
                return Err(ConnectorError::Unauthorized);
            }
            other => other?,
        };
        let mut metadata = cx.connection.metadata.clone();
        if let Some(map) = metadata.as_object_mut() {
            map.insert("repositories".to_owned(), json!(repos));
        } else {
            metadata = json!({"repositories": repos});
        }
        let mut changes = vec![LifecycleChange::Metadata(metadata)];
        let added: Vec<String> = d
            .payload
            .get("repositories_added")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|r| r.get("full_name").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if !added.is_empty() {
            for stream in ["github_pull_request", "github_branch", "github_check_suite"] {
                changes.push(LifecycleChange::Backfill {
                    stream: stream.to_owned(),
                    scope: json!({"repos": added}),
                });
            }
        }
        Ok(Handled::Lifecycle(changes))
    }

    pub(crate) fn installation_id(&self, cx: &ConnCtx) -> Result<u64, ConnectorError> {
        installation_of(&cx.connection).ok_or_else(|| ConnectorError::Permanent {
            code: "bad_installation".to_owned(),
            message: "the connection's account is not an installation id".to_owned(),
        })
    }
}

/// Whether the delivery's installation is the connection's.
fn is_own_installation(cx: &ConnCtx, payload: &Value) -> bool {
    let theirs = payload.pointer("/installation/id").and_then(id_string);
    let ours = installation_of(&cx.connection);
    matches!((theirs, ours), (Some(t), Some(o)) if t == o.to_string())
}

fn handle_installation(action: &str) -> Handled {
    let change = match action {
        "deleted" => {
            LifecycleChange::Status(Status::Revoked, Some("installation_deleted".to_owned()))
        }
        "suspend" => LifecycleChange::Status(Status::Paused, Some("suspended".to_owned())),
        "unsuspend" | "new_permissions_accepted" => LifecycleChange::Status(Status::Active, None),
        _ => return Handled::Ignored("installation_event"),
    };
    Handled::Lifecycle(vec![change])
}
