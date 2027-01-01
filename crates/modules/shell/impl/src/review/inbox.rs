//! Exact-key Inbox items for review; no event resolves all proposals of a target.
use super::{read, repo};
use crate::{ShellDeps, ShellRegistryBuilder, inbox::internal};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_db::{Db, Tx};
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, InboxClass, InboxDraft, InboxTypeSpec, Lifecycle,
    PrimaryAction, Severity, ShellError,
};

pub(crate) const REQUEST: &str = "review.request";
pub(crate) const APPLY_FAILED: &str = "review.apply_failed";
pub(crate) const REQUEST_SPEC: InboxTypeSpec = InboxTypeSpec {
    id: REQUEST,
    class: InboxClass::ReviewRequest,
    severity: Severity::Warn,
    lifecycle: Lifecycle::Condition,
    group_key: None,
    default_channels: &[
        Channel::InApp,
        Channel::EmailImmediate,
        Channel::EmailDigest,
    ],
    resolve_on: &[],
    rate_limit_per_hour: 20,
    done_allowed: false,
};
pub(crate) const FAILED_SPEC: InboxTypeSpec = InboxTypeSpec {
    id: APPLY_FAILED,
    class: InboxClass::Alert,
    severity: Severity::Bad,
    lifecycle: Lifecycle::Event,
    group_key: None,
    default_channels: &[
        Channel::InApp,
        Channel::EmailImmediate,
        Channel::EmailDigest,
    ],
    resolve_on: &[],
    rate_limit_per_hour: 20,
    done_allowed: true,
};
pub(crate) fn register(builder: ShellRegistryBuilder) -> ShellRegistryBuilder {
    let db = builder.review_db.clone();
    builder
        .inbox_type(REQUEST_SPEC)
        .inbox_type(FAILED_SPEC)
        .condition(REQUEST, Arc::new(ReviewCondition { db }))
}
struct ReviewCondition {
    db: Arc<OnceLock<Db>>,
}
#[async_trait]
impl ConditionCheck for ReviewCondition {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(db) = self.db.get() else {
            return true;
        }; // Wiring unavailable: do not resolve work.
        let Some(key) = item
            .dedupe_key
            .as_deref()
            .and_then(|k| k.strip_prefix("review:"))
        else {
            return false;
        };
        let Ok(mut tx) = Tx::begin(db, crate::SCHEMA, cx).await else {
            return true;
        };
        match read::row(&mut tx, cx.principal(), key, false).await {
            Ok(row) => row.reviewable(),
            Err(ShellError::NotFound | ShellError::Forbidden) => false,
            Err(_) => true,
        }
    }
}

pub(crate) async fn raise_request(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    row: &repo::Row,
    principals: Option<HashMap<UserId, Option<Principal>>>,
) -> Result<(), ShellError> {
    if !row.reviewable() {
        return Ok(());
    }
    let key = row.key()?.to_string();
    let mut recipients = Vec::new();
    // The reviewers' principals come from the caller, resolved before its transaction opened,
    // or from one batch call.
    let principals = match principals {
        Some(known) => known,
        None => {
            let users: Vec<UserId> = row
                .reviewers
                .iter()
                .copied()
                .map(UserId::from_uuid)
                .collect();
            deps.identity
                .principals_for(&users, PrincipalKind::Session)
                .await
                .map_err(internal)?
        }
    };
    for user in &row.reviewers {
        let user = UserId::from_uuid(*user);
        let principal = principals.get(&user).cloned().flatten();
        if let Some(principal) = principal {
            let readable = if let Some(target) = row.target_id {
                deps.graph
                    .entity_acl(tx, &principal, &[target])
                    .await
                    .map_err(internal)?
                    .contains_key(&target)
            } else {
                let acl = row.acl()?;
                wrapt_authz::decide(
                    &principal,
                    wrapt_authz::Action::Read,
                    &wrapt_authz::Resource {
                        id: row.id,
                        module: &row.target_module,
                        visibility: acl.visibility,
                        acl_principals: &acl.principals,
                        data_class: acl.data_class,
                    },
                ) == wrapt_authz::Decision::Allow
            };
            if readable {
                recipients.push(user);
            }
        }
    }
    if recipients.is_empty() {
        return Ok(());
    }
    let project_id = super::destination::current(deps, tx, row).await?;
    let draft = InboxDraft {
        project_id,
        type_id: REQUEST.into(),
        recipients,
        subject_ref: row
            .target_ref
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(internal)?,
        source_ref: Some(key.clone()),
        title: format!("Review {key}"),
        body_md: String::new(),
        due_at: None,
        group_vars: Default::default(),
        primary_action: PrimaryAction::Review,
        dedupe_key: Some(format!("review:{key}")),
        test: false,
    };
    if let Some(id) = row.target_id {
        crate::inbox::raise_known_in(deps, tx, cx, draft, id).await?;
    } else {
        crate::inbox::raise_in(deps, tx, cx, draft).await?;
    }
    Ok(())
}
pub(crate) async fn resolve(
    deps: &ShellDeps,
    tx: &mut Tx,
    row: &repo::Row,
) -> Result<(), ShellError> {
    crate::inbox::resolve_in(deps, tx, REQUEST, &format!("review:{}", row.key()?)).await?;
    Ok(())
}

pub(crate) async fn raise_failed(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    row: &repo::Row,
    unknown: bool,
) -> Result<(), ShellError> {
    let key = row.key()?.to_string();
    let title = match (unknown, row.op.as_deref()) {
        (true, Some("revert")) => format!("Check whether {key} was undone: nobody knows"),
        (true, _) => format!("Check whether {key} was applied: nobody knows"),
        _ => format!("{key} could not be applied"),
    };
    let project_id = super::destination::current(deps, tx, row).await?;
    let draft = InboxDraft {
        project_id,
        type_id: APPLY_FAILED.into(),
        recipients: vec![cx.actor().user_id()],
        subject_ref: row
            .target_ref
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(internal)?,
        source_ref: Some(key.clone()),
        title,
        body_md: String::new(),
        due_at: None,
        group_vars: Default::default(),
        primary_action: PrimaryAction::Review,
        dedupe_key: None,
        test: false,
    };
    if let Some(id) = row.target_id {
        crate::inbox::raise_known_in(deps, tx, cx, draft, id).await?;
    } else {
        crate::inbox::raise_in(deps, tx, cx, draft).await?;
    }
    Ok(())
}
