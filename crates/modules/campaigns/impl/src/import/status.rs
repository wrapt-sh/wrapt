//! Account status changes and their Inbox notices (plan D9). The status is what the importer is
//! allowed to do; a problem status raises one `campaigns.ad_account_attention` item for the
//! administrators (a condition, resolved when the status returns to `active` or `off`). Titles
//! never name an account or a campaign by name.

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_events::Events;
use wrapt_shell_api::{InboxDraft, PrimaryAction};

use super::repo::{self, AccountRow};
use crate::CampaignsDeps;
use crate::inbox::{AD_ACCOUNT_ATTENTION, AD_TOKEN_EXPIRING};
use crate::service::Failure;

/// The statuses that need a person.
pub(crate) const PROBLEM: &[&str] = &[
    "needs_reauth",
    "unavailable",
    "blocked_currency",
    "needs_setup",
];

/// What to tell the Inbox after the transaction committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Notice {
    Attention {
        account: Uuid,
        project: Option<Uuid>,
        platform: String,
        status: String,
        detail: String,
    },
    Recovered {
        account: Uuid,
    },
}

pub(crate) fn attention_key(account: Uuid) -> String {
    format!("ad_account_attention:{account}")
}

pub(crate) fn expiring_key(account: Uuid, days: i64) -> String {
    format!("ad_token_expiring:{account}:{days}")
}

/// Sets an account's status and detail, queueing the notice when it entered or left a problem.
/// Nothing changes when the account already has this status and detail.
pub(crate) async fn change_status(
    events: &Events,
    tx: &mut Tx,
    account: &AccountRow,
    status: &str,
    detail: &str,
    now: Timestamp,
    notices: &mut Vec<Notice>,
) -> Result<(), Failure> {
    if account.status == status && account.status_detail == detail {
        return Ok(());
    }
    repo::set_status(tx, account.id, status, detail, now).await?;
    if account.status != status {
        super::emit::account_status_changed(events, tx, account, status).await?;
    }
    if PROBLEM.contains(&status) {
        notices.push(Notice::Attention {
            account: account.id,
            project: account.project_id,
            platform: account.platform.clone(),
            status: status.to_owned(),
            detail: detail.to_owned(),
        });
    } else if PROBLEM.contains(&account.status.as_str()) {
        notices.push(Notice::Recovered {
            account: account.id,
        });
    }
    Ok(())
}

fn platform_label(platform: &str) -> &'static str {
    match platform {
        "meta" => "Meta Ads",
        "google" => "Google Ads",
        "linkedin" => "LinkedIn Ads",
        _ => "Ad platform",
    }
}

/// The active administrators.
pub(crate) async fn admin_ids(deps: &CampaignsDeps, cx: &Ctx) -> Vec<Uuid> {
    let mut admins = Vec::new();
    let mut after = None;
    loop {
        let Ok(page) = deps
            .identity
            .list_users(cx, after, wrapt_identity::USER_PAGE_MAX)
            .await
        else {
            return admins;
        };
        admins.extend(
            page.users
                .iter()
                .filter(|u| {
                    u.role == wrapt_core::principal::Role::Admin
                        && u.status == wrapt_identity::UserStatus::Active
                        && !u.is_system
                })
                .map(|u| u.id.as_uuid()),
        );
        match page.next {
            Some(next) => after = Some(next),
            None => return admins,
        }
    }
}

fn draft(
    type_id: &str,
    project: Option<Uuid>,
    admins: &[Uuid],
    title: String,
    key: String,
) -> InboxDraft {
    InboxDraft {
        project_id: project,
        type_id: type_id.to_owned(),
        recipients: admins.iter().copied().map(UserId::from_uuid).collect(),
        subject_ref: None,
        source_ref: Some(super::tick::SPEND_IMPORT_TICK.to_owned()),
        title,
        body_md: String::new(),
        due_at: None,
        group_vars: Default::default(),
        primary_action: PrimaryAction::Open,
        dedupe_key: Some(key),
        test: false,
    }
}

fn reason(status: &str) -> &'static str {
    match status {
        "needs_reauth" => "sign in again",
        "unavailable" => "the platform says it is not reachable",
        "blocked_currency" => "its currency differs from the project's",
        _ => "setup is needed",
    }
}

/// Raises and resolves the notices; best effort (the tick raises what is still wrong again).
pub(crate) async fn deliver(deps: &CampaignsDeps, cx: &Ctx, notices: &[Notice]) {
    if notices.is_empty() {
        return;
    }
    let Some(inbox) = deps.inbox.get() else {
        return;
    };
    let admins = admin_ids(deps, cx).await;
    for n in notices {
        match n {
            Notice::Attention {
                account,
                project,
                platform,
                status,
                ..
            } => {
                if admins.is_empty() {
                    continue;
                }
                let d = draft(
                    AD_ACCOUNT_ATTENTION,
                    *project,
                    &admins,
                    format!(
                        "{} account needs attention: {}",
                        platform_label(platform),
                        reason(status)
                    ),
                    attention_key(*account),
                );
                if inbox.raise(cx, d).await.is_err() {
                    tracing::warn!("an ad account notice could not be raised");
                }
            }
            Notice::Recovered { account } => {
                if inbox
                    .resolve(cx, AD_ACCOUNT_ATTENTION, &attention_key(*account))
                    .await
                    .is_err()
                {
                    tracing::warn!("an ad account notice could not be resolved");
                }
            }
        }
    }
}

/// Raises the token-expiring warning of one account.
pub(crate) async fn raise_expiring(
    deps: &CampaignsDeps,
    cx: &Ctx,
    account: &AccountRow,
    days: i64,
) -> bool {
    let Some(inbox) = deps.inbox.get() else {
        return false;
    };
    let admins = admin_ids(deps, cx).await;
    if admins.is_empty() {
        return false;
    }
    let d = draft(
        AD_TOKEN_EXPIRING,
        account.project_id,
        &admins,
        format!(
            "The {} access token expires within {days} days",
            platform_label(&account.platform)
        ),
        expiring_key(account.id, days),
    );
    inbox.raise(cx, d).await.is_ok()
}
