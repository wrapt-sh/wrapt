//! The sync streams (D17): `github_pull_request`, `github_branch` and `github_check_suite`.
//!
//! The cursor is `{repos, index, page, since}`; the check suite stream adds `listed` (the
//! repository's open pull requests are all listed) and `shas` (the head commits still to read),
//! written only when set. The core writes a backfill's scope as
//! `{repos: [...]}` before the first call; a missing or empty `repos` means every repository of
//! the connection.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::events::Origin;
use wrapt_integrations_api::sdk::{
    Budget, ConnCtx, ConnectorError, NormalizedItem, SyncMode, SyncPage, SyncSource,
};

use crate::connector::GithubConnector;
use crate::model::{
    ApiBranch, ApiPull, Provenance, RepoMeta, branch_payload, check_suite_payload, find_by_name,
    pull_payload, repos_of,
};

/// GitHub's largest page.
const PER_PAGE: &str = "100";
/// How far back the first reconcile looks.
const FIRST_RECONCILE_DAYS: i64 = 7;

struct Cursor {
    repos: Vec<String>,
    index: usize,
    page: u32,
    since: Option<Timestamp>,
    /// Check suites: the current repository's pull request listing is finished.
    listed: bool,
    /// Check suites: head commits still to read.
    shas: Vec<String>,
}

impl Cursor {
    fn read(cursor: Option<&Value>, all: &[RepoMeta], since: Option<Timestamp>) -> Self {
        let scoped: Vec<String> = cursor
            .and_then(|c| c.get("repos"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let repos = if scoped.is_empty() {
            all.iter().map(|r| r.full_name.clone()).collect()
        } else {
            scoped
        };
        let number = |key: &str| cursor.and_then(|c| c.get(key)).and_then(Value::as_u64);
        Self {
            repos,
            index: number("index")
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0),
            page: number("page")
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n >= 1)
                .unwrap_or(1),
            since: cursor
                .and_then(|c| c.get("since"))
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .or(since),
            listed: cursor
                .and_then(|c| c.get("listed"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            shas: cursor
                .and_then(|c| c.get("shas"))
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    fn to_value(&self) -> Value {
        let mut value = json!({
            "repos": self.repos,
            "index": self.index,
            "page": self.page,
            "since": self.since,
        });
        if let Some(map) = value.as_object_mut() {
            if self.listed {
                map.insert("listed".to_owned(), json!(true));
            }
            if !self.shas.is_empty() {
                map.insert("shas".to_owned(), json!(self.shas));
            }
        }
        value
    }

    fn next_repo(&mut self) {
        self.index += 1;
        self.page = 1;
        self.listed = false;
        self.shas.clear();
    }
}

fn origin_of(mode: SyncMode) -> Origin {
    match mode {
        SyncMode::Backfill => Origin::Backfill,
        SyncMode::Reconcile | SyncMode::Incremental => Origin::Reconcile,
    }
}

fn provenance(mode: SyncMode) -> Provenance {
    Provenance {
        origin: origin_of(mode),
        action: None,
        delivery_id: None,
        sender_login: None,
    }
}

#[async_trait]
impl SyncSource for GithubConnector {
    async fn sync(
        &self,
        cx: &ConnCtx,
        stream: &str,
        mode: SyncMode,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        if !matches!(
            stream,
            "github_pull_request" | "github_branch" | "github_check_suite"
        ) {
            return Err(ConnectorError::Permanent {
                code: "unknown_stream".to_owned(),
                message: format!("GitHub has no stream `{stream}`"),
            });
        }
        let pulls = stream == "github_pull_request";
        let checks = stream == "github_check_suite";
        let installation = self.installation_id(cx)?;
        let known = repos_of(&cx.connection);
        let reconciling = mode != SyncMode::Backfill;
        let since = budget.since.or_else(|| {
            reconciling.then(|| {
                Timestamp::from_jiff(
                    cx.now.as_jiff() - jiff::SignedDuration::from_hours(24 * FIRST_RECONCILE_DAYS),
                )
            })
        });
        let mut cur = Cursor::read(cursor.as_ref(), &known, since);

        // Real time spent, so the budget holds whatever clock the core runs on.
        let allowed = budget
            .deadline
            .as_jiff()
            .duration_since(cx.now.as_jiff())
            .as_secs();
        let allowed = Duration::from_secs(u64::try_from(allowed).unwrap_or(0));
        let started = Instant::now();
        let mut pages = 0_u32;
        let mut items: Vec<NormalizedItem> = Vec::new();

        while cur.index < cur.repos.len() {
            if pages > 0 && (pages >= budget.max_pages || started.elapsed() >= allowed) {
                break;
            }
            let Some(repo) = find_by_name(&known, &cur.repos[cur.index]).cloned() else {
                cur.next_repo();
                continue;
            };
            let Some((owner, name)) = repo.full_name.split_once('/') else {
                cur.next_repo();
                continue;
            };
            if checks {
                // Every suite on every open pull request's head, with no `since` filter: the
                // reconcile is daily and the version makes a repeat harmless, while a filter
                // would miss a suite that finished before its pull request was opened.
                let step = if cur.listed {
                    let Some(sha) = cur.shas.first().cloned() else {
                        cur.next_repo();
                        continue;
                    };
                    match self.commit_check_suites(cx, owner, name, &sha).await {
                        Ok(found) => {
                            pages += 1;
                            cur.shas.remove(0);
                            for suite in found.unwrap_or_default() {
                                let payload = check_suite_payload(
                                    &cx.connection,
                                    installation,
                                    &repo,
                                    suite,
                                    origin_of(mode),
                                    None,
                                    cx.now,
                                );
                                let full_name = payload.repository.full_name.clone();
                                items.push(
                                    NormalizedItem::github_check_suite(payload)
                                        .with_binding("github_repo", &full_name),
                                );
                            }
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    let query = [
                        ("state", "open".to_owned()),
                        ("per_page", PER_PAGE.to_owned()),
                        ("page", cur.page.to_string()),
                    ];
                    match self.get(cx, &["repos", owner, name, "pulls"], &query).await {
                        Ok(reply) => {
                            pages += 1;
                            let more = reply.has_next();
                            let batch: Vec<ApiPull> = reply.json()?;
                            for pull in &batch {
                                let sha = pull.head_sha();
                                if !cur.shas.iter().any(|s| s == sha) {
                                    cur.shas.push(sha.to_owned());
                                }
                            }
                            if more {
                                cur.page += 1;
                            } else {
                                cur.listed = true;
                            }
                            Ok(())
                        }
                        // The repository left the installation since the scope was written.
                        Err(ConnectorError::NotFound) => {
                            cur.next_repo();
                            continue;
                        }
                        Err(e) => Err(e),
                    }
                };
                match step {
                    Ok(()) => {
                        if cur.listed && cur.shas.is_empty() {
                            cur.next_repo();
                        }
                        continue;
                    }
                    // As below: hand over what was read.
                    Err(
                        ConnectorError::RateLimited { .. }
                        | ConnectorError::Unavailable { .. }
                        | ConnectorError::Transient(_),
                    ) if pages > 0 => break,
                    Err(other) => return Err(other),
                }
            }
            let mut query = vec![
                ("per_page", PER_PAGE.to_owned()),
                ("page", cur.page.to_string()),
            ];
            if pulls {
                if reconciling {
                    query.splice(
                        0..0,
                        [
                            ("state", "all".to_owned()),
                            ("sort", "updated".to_owned()),
                            ("direction", "desc".to_owned()),
                        ],
                    );
                } else {
                    query.insert(0, ("state", "open".to_owned()));
                }
            }
            let segment = if pulls { "pulls" } else { "branches" };
            let reply = match self.get(cx, &["repos", owner, name, segment], &query).await {
                Ok(reply) => reply,
                // The repository left the installation since the scope was written.
                Err(ConnectorError::NotFound) => {
                    cur.next_repo();
                    continue;
                }
                // Later pages of a run that read some: hand over what was read (the core commits
                // it with the cursor at the failed page) and let the next call meet the same
                // limit or outage with nothing to lose, so the retry delay applies and the run
                // continues from here, not from the first page.
                Err(
                    ConnectorError::RateLimited { .. }
                    | ConnectorError::Unavailable { .. }
                    | ConnectorError::Transient(_),
                ) if pages > 0 => break,
                Err(other) => return Err(other),
            };
            pages += 1;
            let mut finished_repo = !reply.has_next();
            if pulls {
                let batch: Vec<ApiPull> = reply.json()?;
                for pull in batch {
                    if reconciling && cur.since.is_some_and(|s| pull.updated_at() < s) {
                        // Newest first: everything after this is older than the last run.
                        finished_repo = true;
                        break;
                    }
                    let payload =
                        pull_payload(&cx.connection, installation, &repo, pull, provenance(mode));
                    let full_name = payload.repository.full_name.clone();
                    items.push(
                        NormalizedItem::github_pull_request(payload)
                            .with_binding("github_repo", &full_name),
                    );
                }
            } else {
                let batch: Vec<ApiBranch> = reply.json()?;
                let version = cx.now.as_jiff().as_millisecond();
                for branch in batch {
                    let sha = branch.head_sha();
                    let payload = branch_payload(
                        &cx.connection,
                        installation,
                        &repo,
                        &branch.name,
                        Some(sha),
                        None,
                        provenance(mode),
                    );
                    let full_name = payload.repository.full_name.clone();
                    items.push(
                        NormalizedItem::github_branch(payload, version)
                            .with_binding("github_repo", &full_name),
                    );
                }
            }
            if finished_repo {
                cur.next_repo();
            } else {
                cur.page += 1;
            }
        }

        let done = cur.index >= cur.repos.len();
        Ok(SyncPage {
            items,
            cursor: (!done).then(|| cur.to_value()),
            done,
        })
    }
}
