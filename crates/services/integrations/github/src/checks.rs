//! Reading the check suites of one commit, shared by the webhook and the sync (D17).

use wrapt_integrations_api::sdk::{ConnCtx, ConnectorError};

use crate::connector::GithubConnector;
use crate::model::{ApiCheckSuite, ApiCheckSuites};

/// GitHub's largest page.
const PER_PAGE: &str = "100";
/// A commit never has more than this many pages of suites (1,000 suites).
const MAX_PAGES: u32 = 10;

impl GithubConnector {
    /// Every check suite of commit `sha`, or `None` when GitHub has no such commit (404, or 422
    /// "No commit found for SHA").
    pub(crate) async fn commit_check_suites(
        &self,
        cx: &ConnCtx,
        owner: &str,
        name: &str,
        sha: &str,
    ) -> Result<Option<Vec<ApiCheckSuite>>, ConnectorError> {
        let mut suites = Vec::new();
        for page in 1..=MAX_PAGES {
            let query = [
                ("per_page", PER_PAGE.to_owned()),
                ("page", page.to_string()),
            ];
            let reply = match self
                .get(
                    cx,
                    &["repos", owner, name, "commits", sha, "check-suites"],
                    &query,
                )
                .await
            {
                Ok(reply) => reply,
                Err(ConnectorError::NotFound) => return Ok(None),
                Err(ConnectorError::Permanent { code, .. }) if code == "unprocessable" => {
                    return Ok(None);
                }
                Err(other) => return Err(other),
            };
            let more = reply.has_next();
            suites.extend(reply.json::<ApiCheckSuites>()?.check_suites);
            if !more {
                break;
            }
        }
        Ok(Some(suites))
    }
}
