//! The daily check: the server reads the list of each marketplace once a day, as Refresh does by
//! hand, and says at the plugin when there is something newer. It never installs anything and never
//! accepts a key. An administrator can switch it off (`plugins.check_updates`).

use std::collections::BTreeMap;

use serde_json::json;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{Ctx, Timestamp};
use wrapt_plugin_sdk::PLUGIN_API;
use wrapt_plugin_sdk::marketplace::Reading;
use wrapt_plugins_api::{
    MarketplaceCheck, MarketplaceProblem, PluginState, PluginView, PluginsError, RefreshMarketplace,
};

use crate::error::{db, sqlx_err};
use crate::install::FIRST_PARTY;
use crate::marketplace::ReadFor;
use crate::repo::{self, MarketRow};
use crate::service::Plugins;

/// How long to wait after a check that did not work, in microseconds.
const AN_HOUR: i64 = 3_600_000_000;
/// How long the list of a marketplace is good for.
const A_DAY: i64 = 24 * AN_HOUR;

/// What [`Plugins::check_updates`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChecksReport {
    /// The marketplaces it read.
    pub read: usize,
    /// How many of them did not work.
    pub failed: usize,
}

/// Whether it is time to read a marketplace again. It is too when the last time is yet to come: the
/// clock was wrong then.
fn is_due(row: &MarketRow, now: Timestamp) -> bool {
    let Some(last) = row.checked_at else {
        return true;
    };
    let pause = if row.check_error.is_some() {
        AN_HOUR
    } else {
        A_DAY
    };
    !(0..pause).contains(&(now.as_microsecond() - last.as_microsecond()))
}

/// The last check of a marketplace. Why it did not work is for administrators: it can name
/// addresses and keys.
pub(crate) fn last_check(row: &MarketRow, admin: bool) -> Option<MarketplaceCheck> {
    let problem = row.check_error.as_ref().filter(|_| admin);
    Some(MarketplaceCheck {
        at: row.checked_at?,
        problem: problem.and_then(|p| serde_json::from_value(p.clone()).ok()),
    })
}

impl Plugins {
    /// Reads the list of every marketplace whose time has come. One that cannot be read keeps its
    /// old list and says why, and does not stop the others.
    ///
    /// # Errors
    /// [`PluginsError::Forbidden`] for everybody but the server itself, and a database failure.
    pub async fn check_updates(&self, cx: &Ctx) -> Result<ChecksReport, PluginsError> {
        if cx.principal().kind != PrincipalKind::System {
            return Err(PluginsError::Forbidden);
        }
        let mut report = ChecksReport::default();
        if !self.deps.policy.check_updates() {
            return Ok(report);
        }
        let mut tx = self.begin(cx).await?;
        let rows = repo::markets(&mut tx).await.map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let now = cx.now();
        let due = rows
            .iter()
            .filter(|r| r.removed_at.is_none() && r.id != FIRST_PARTY)
            .filter(|r| self.must_be_available(&r.id, Some(r)).is_ok() && is_due(r, now));
        for row in due {
            report.read += 1;
            let input = RefreshMarketplace::default();
            let read = self.refresh_inner(cx, &row.id, &input, ReadFor::TheCheck);
            match read.await {
                Ok(_) => {}
                Err(PluginsError::Refused { code, message, .. }) => {
                    report.failed += 1;
                    tracing::warn!(marketplace = row.id, code, message, "a list was not taken");
                    let before = row.check_error.as_ref().and_then(|e| e["code"].as_str());
                    if before != Some(code) {
                        self.record_refusal(cx, "marketplace_refresh", code).await;
                    }
                }
                Err(e @ PluginsError::Unavailable) => return Err(e),
                Err(e) => {
                    report.failed += 1;
                    tracing::warn!(marketplace = row.id, error = %e, "a list could not be read");
                }
            }
        }
        Ok(report)
    }

    /// Notes why a marketplace could not be read, so that the page can say it later.
    pub(crate) async fn note_failed_check(
        &self,
        cx: &Ctx,
        id: &str,
        error: &PluginsError,
    ) -> Result<(), PluginsError> {
        let PluginsError::Refused {
            code,
            message,
            details,
        } = error
        else {
            return Ok(());
        };
        let problem = MarketplaceProblem {
            code: (*code).to_owned(),
            message: message.clone(),
            details: details.clone(),
        };
        let mut tx = self.begin(cx).await?;
        repo::check_failed(&mut tx, id, cx.now(), &json!(problem))
            .await
            .map_err(sqlx_err)?;
        tx.commit().await.map_err(|e| db(&e))
    }

    /// Says at each plugin what the stored list of its marketplace has: a newer version that this
    /// Wrapt can run, and whether the installed one was taken back.
    pub(crate) fn add_news(&self, plugins: &mut [PluginView], markets: &[MarketRow]) {
        let core = self.deps.policy.core_version();
        let mut lists: BTreeMap<&str, Option<Reading>> = BTreeMap::new();
        for plugin in plugins {
            if plugin.marketplace == FIRST_PARTY || plugin.state == PluginState::Purged {
                continue;
            }
            let Some(market) = markets
                .iter()
                .find(|m| m.id == plugin.marketplace && m.removed_at.is_none())
            else {
                continue;
            };
            let list = lists
                .entry(&market.id)
                .or_insert_with(|| self.stored_index(market));
            let Some(list) = list else { continue };
            let Ok(Some(entry)) = list.find(&plugin.id) else {
                continue;
            };
            let Ok(installed) = semver::Version::parse(&plugin.version) else {
                continue;
            };
            plugin.withdrawn = entry
                .versions
                .iter()
                .any(|v| v.version == installed && v.yanked);
            // A removed plugin is not updated.
            if plugin.state != PluginState::Maintenance {
                plugin.update = list
                    .choose_version(entry, &core, PLUGIN_API, None)
                    .ok()
                    .filter(|v| v.version > installed)
                    .map(|v| v.version.to_string());
            }
        }
    }
}
