//! The ad-spend import's REST contract (CM6a, plan D12): accounts, the mapping queue, runs and the
//! unattributed view. None of these carries a token, a secret or the connection that discovered
//! an account.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Date, Timestamp};

use crate::Money;
use crate::patch::{nullable, present};

/// An ad account of an ad platform, in one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdAccount {
    /// The account's id in Campaigns.
    pub id: Uuid,
    /// `meta`, `google` or `linkedin`.
    pub platform: String,
    /// The platform's own account id.
    pub platform_account_id: String,
    /// The account's name on the platform.
    pub name: String,
    /// The account's currency; it must equal the project's for spend to be imported.
    pub currency: String,
    /// The account's time zone, an IANA name.
    pub timezone: String,
    /// `active`, `off`, `needs_reauth`, `unavailable`, `blocked_currency` or `needs_setup`.
    pub status: String,
    /// What is wrong, when something is; empty otherwise.
    pub status_detail: String,
    /// The project the account belongs to.
    pub project_id: Uuid,
    /// The admin's start of the history to import, when one was given.
    pub backfill_from: Option<Date>,
    /// When a run last completed.
    pub last_success_at: Option<Timestamp>,
    /// When the connection's access expires, when the platform says.
    pub token_expires_at: Option<Timestamp>,
}

/// `GET /campaigns/import/accounts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdAccountList {
    /// The accounts of the projects the caller reaches, oldest first.
    pub items: Vec<AdAccount>,
}

/// Where an account is switched to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdAccountSwitch {
    /// Start importing.
    On,
    /// Stop importing; the rows already imported stay.
    Off,
}

/// `PATCH /campaigns/import/accounts/{id}`: administrators only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AdAccountPatch {
    /// Switches the account on or off.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub status: Option<AdAccountSwitch>,
    /// With `status: on`, the first day to import (never older than twelve months).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub backfill_from: Option<Date>,
}

/// `POST /campaigns/import/accounts/{id}:resync`: re-read a window of an active account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AdResync {
    /// The first day; the default is 90 days before yesterday.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub from: Option<Date>,
    /// The last day; the default is yesterday. Today is never imported.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub to: Option<Date>,
}

/// An ad campaign or ad set of a platform and where it stands in mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdObject {
    /// The object's id in Campaigns.
    pub id: Uuid,
    /// The account it belongs to.
    pub account_id: Uuid,
    /// `meta`, `google` or `linkedin`.
    pub platform: String,
    /// The platform's own object id.
    pub platform_object_id: String,
    /// `campaign` or `adset`.
    pub kind: String,
    /// The object's name on the platform.
    pub name: String,
    /// The ad campaign an ad set belongs to.
    pub parent_id: Option<Uuid>,
    /// `unmapped`, `ambiguous`, `mapped` or `ignored`.
    pub state: String,
    /// The campaign key, `MC-n`, when it is mapped and the caller can read that campaign.
    pub campaign: Option<String>,
    /// Who decided the mapping: `manual`, `utm` or `naming`.
    pub how: Option<String>,
    /// Why the object is ignored.
    pub ignore_reason: Option<String>,
    /// Spend of the last 30 days; absent when no day was imported.
    pub spend_30d: Option<Money>,
    /// When the platform first reported the object.
    pub first_seen_at: Timestamp,
    /// When the platform last reported it.
    pub last_seen_at: Timestamp,
    /// The distinct `utm_campaign` values the object's ads carry (CM6d, additive).
    #[serde(default)]
    pub utm_values: Vec<String>,
    /// The campaign a person probably meant, only for a UTM that is a campaign key in another
    /// case; never a similarity guess (CM6d, additive).
    #[serde(default)]
    pub suggestion: Option<AdObjectSuggestion>,
    /// The name of the ad campaign an ad set belongs to (CM6d, additive).
    #[serde(default)]
    pub parent_name: Option<String>,
}

/// A suggested mapping of an unmapped object; never applied without a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdObjectSuggestion {
    /// The campaign key, `MC-n`.
    pub campaign: String,
    /// Why it is suggested, a sentence.
    pub reason: String,
}

/// `GET /campaigns/import/objects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdObjectList {
    /// The objects, biggest 30-day spend first (at most 500).
    pub items: Vec<AdObject>,
    /// Whether more objects matched than are listed.
    pub truncated: bool,
}

/// `PATCH /campaigns/import/objects/{id}`: exactly one of `campaign` or `ignored`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AdObjectPatch {
    /// A campaign key, `MC-n`, maps the object to it; `null` clears the mapping.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub campaign: Option<Option<String>>,
    /// `true` ignores the object (with `ignore_reason`); `false` takes it back into the queue.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub ignored: Option<bool>,
    /// Why the object is ignored, at most 500 characters.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub ignore_reason: Option<String>,
}

/// One import run of an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdImportRun {
    /// The run's id.
    pub id: Uuid,
    /// The account it reads.
    pub account_id: Uuid,
    /// `daily`, `backfill`, `resync`, `remap` or `monthly`.
    pub kind: String,
    /// `requested`, `running`, `completed` or `failed`.
    pub status: String,
    /// First day of the window.
    pub window_from: Date,
    /// Last day of the window.
    pub window_to: Date,
    /// Days the platform reported.
    pub days_read: i64,
    /// Days whose numbers changed.
    pub days_changed: i64,
    /// Spend entries written.
    pub entries_written: i64,
    /// Why a failed run failed; a code, never a response body.
    pub error_code: Option<String>,
    /// When the run was requested.
    pub requested_at: Timestamp,
    /// When the connector started reading.
    pub started_at: Option<Timestamp>,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
}

/// `GET /campaigns/import/runs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdImportRunList {
    /// The newest runs first (at most 100).
    pub items: Vec<AdImportRun>,
    /// Whether more runs matched than are listed.
    pub truncated: bool,
}

/// Imported spend that is mapped to no campaign, for one platform, month and currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdUnattributed {
    /// `meta`, `google` or `linkedin`.
    pub platform: String,
    /// The month, `YYYY-MM`.
    pub month: String,
    /// The spend of the month.
    pub amount: Money,
    /// How many unmapped objects spent in it.
    pub objects: i64,
}

/// `GET /campaigns/import/unattributed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdUnattributedList {
    /// Newest month first.
    pub items: Vec<AdUnattributed>,
}

/// What one ad platform contributes to one campaign (CM6d).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ImportSource {
    /// `meta`, `google` or `linkedin`.
    pub platform: String,
    /// The imported spend recorded on the campaign, the sum of its imported entries (so an ad set
    /// mapped elsewhere is already taken out of its parent campaign).
    pub spend: Money,
    /// Impressions of the days that count for the campaign, attributed like the spend.
    pub impressions: i64,
    /// Clicks, attributed like the spend.
    pub clicks: i64,
    /// The first imported day.
    pub first_day: Option<Date>,
    /// The day the import is complete through: the earliest, over the accounts that feed the
    /// campaign, of each account's latest completed run's last day. `null` when an account has
    /// no completed run yet.
    pub imported_through: Option<Date>,
    /// The date of the last success of an account that needs attention (`needs_reauth` or
    /// `unavailable`); `null` otherwise.
    pub stale_since: Option<Date>,
    /// How many ad objects are mapped to the campaign on this platform.
    pub objects: i64,
    /// The worst account status among the accounts that feed the campaign: `needs_reauth`,
    /// `unavailable`, `blocked_currency`, `needs_setup`, `off`, then `active`.
    pub status: String,
    /// Days stored as restated after the campaign closed whose amount differs from the entry
    /// (ADR-0108 section 5); they wait for a person to apply them.
    pub pending_restatements: i64,
}

/// The platform-reported reach of one mapped object over one window. Never summed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ImportReach {
    /// `meta`, `google` or `linkedin`.
    pub platform: String,
    /// The object's name on the platform.
    pub object: String,
    /// `campaign` or `adset`.
    pub kind: String,
    /// First day of the window.
    pub window_from: Date,
    /// Last day of the window.
    pub window_to: Date,
    /// Unique people reached; 0 when `available` is false.
    pub reach: i64,
    /// Whether the platform marks the figure as approximate.
    pub approximate: bool,
    /// False when the figure cannot be attributed to this campaign.
    pub available: bool,
    /// Why it is unavailable: `ad_set_override` (an ad set of the object is mapped to another
    /// campaign, so the whole-campaign reach is not this campaign's).
    pub reason: Option<String>,
}

/// A hand entry that may count the same spend as an imported day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ImportOverlap {
    /// The hand entry.
    pub entry_id: Uuid,
    /// Its day.
    pub date: Date,
    /// Its amount.
    pub amount: Money,
    /// Its channel text.
    pub channel: String,
    /// The platform whose imported day it falls on.
    pub platform: String,
}

/// `GET /campaigns/{key}/import`: what the ad import contributes to one campaign. Empty lists
/// when nothing was imported.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignImport {
    /// One row per platform, by platform name.
    pub sources: Vec<ImportSource>,
    /// Reach per mapped object and window.
    pub reach: Vec<ImportReach>,
    /// Hand entries on days that were also imported.
    pub overlaps: Vec<ImportOverlap>,
}

/// One ad connector, as Campaigns shows it (CM6d). The provider is not listed when no ad
/// connector exists on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdConnectorInfo {
    /// The provider id, for example `meta_ads`.
    pub provider: String,
    /// The display name, for example "Meta Ads".
    pub name: String,
    /// The platform its accounts belong to: `meta`, `google` or `linkedin`.
    pub platform: String,
    /// Whether the connector's plugin is installed and active.
    pub installed: bool,
    /// Whether an organization connection exists.
    pub connected: bool,
}

/// `GET /campaigns/import/connectors`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdConnectorList {
    /// The ad connectors of this server.
    pub items: Vec<AdConnectorInfo>,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::CampaignsError;
    use serde_json::json;
    use wrapt_core::{ErrorCode, HasErrorCode};

    #[test]
    fn the_import_failures_are_conflicts_with_stable_module_codes() {
        for (error, code) in [
            (CampaignsError::SpendImported, "campaigns.spend_imported"),
            (CampaignsError::ImportRunOpen, "campaigns.import_run_open"),
            (
                CampaignsError::ImportAccountInactive,
                "campaigns.import_account_inactive",
            ),
        ] {
            assert_eq!(error.module_code(), Some(code));
            assert_eq!(error.error_code(), ErrorCode::Conflict);
        }
    }

    #[test]
    fn patches_tell_absent_from_null_and_refuse_unknown_members() {
        let p: AdObjectPatch = serde_json::from_value(json!({"campaign": null})).unwrap();
        assert_eq!(p.campaign, Some(None));
        let p: AdObjectPatch = serde_json::from_value(json!({"campaign": "MC-7"})).unwrap();
        assert_eq!(p.campaign, Some(Some("MC-7".into())));
        let p: AdObjectPatch = serde_json::from_value(json!({"ignored": true})).unwrap();
        assert_eq!((p.campaign, p.ignored), (None, Some(true)));
        assert!(serde_json::from_value::<AdObjectPatch>(json!({"nope": 1})).is_err());
        assert!(serde_json::from_value::<AdAccountPatch>(json!({"status": "maybe"})).is_err());
        let p: AdAccountPatch =
            serde_json::from_value(json!({"status": "on", "backfill_from": "2026-10-01"})).unwrap();
        assert_eq!(p.status, Some(AdAccountSwitch::On));
        assert!(p.backfill_from.is_some());
    }

    #[test]
    fn an_account_serializes_no_connection_or_secret() {
        let a = AdAccount {
            id: Uuid::nil(),
            platform: "meta".into(),
            platform_account_id: "act_1".into(),
            name: "Acme Ads".into(),
            currency: "USD".into(),
            timezone: "UTC".into(),
            status: "active".into(),
            status_detail: String::new(),
            project_id: Uuid::nil(),
            backfill_from: None,
            last_success_at: None,
            token_expires_at: None,
        };
        let text = serde_json::to_string(&a).unwrap();
        for banned in ["secret", "access_token", "connection"] {
            assert!(!text.contains(banned), "{text}");
        }
    }
}
