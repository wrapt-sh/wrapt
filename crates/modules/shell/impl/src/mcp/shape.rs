//! Shared shell tool presentation: names, untrusted text and complete JSON budgets.

use crate::{ShellDeps, inbox::internal};
use std::collections::HashMap;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wrapt_core::{Actor, Ctx, ErrorCode, id::UserId};
use wrapt_db::Tx;
use wrapt_mcp_api::{ToolError, untrusted};

pub(super) const BUDGET: usize = 24_000;

pub(super) fn parse<T: DeserializeOwned>(args: &Value) -> Result<T, ToolError> {
    serde_json::from_value(args.clone())
        .map_err(|_| ToolError::new(ErrorCode::ValidationFailed, "invalid tool arguments"))
}

pub(super) fn limit(value: Option<u16>) -> Result<u16, ToolError> {
    let limit = value.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(ToolError::new(
            ErrorCode::ValidationFailed,
            "limit must be 1 to 100",
        ));
    }
    Ok(limit)
}

pub(super) fn fits(value: &Value) -> Result<bool, ToolError> {
    Ok(serde_json::to_string(value)
        .map_err(internal)?
        .chars()
        .count()
        <= BUDGET)
}

pub(super) fn too_large() -> ToolError {
    ToolError::new(
        ErrorCode::PayloadTooLarge,
        "one item exceeds the 24,000-character result budget",
    )
}

pub(super) fn text(source: &str, value: Option<&str>) -> Value {
    value.map_or(Value::Null, |s| untrusted::untrusted(source, s))
}

/// Display names by user id, read once per page.
pub(super) type Names = HashMap<UserId, String>;

/// The names of `ids` in one batched directory read under the caller's visibility, as the
/// single-person lookup applies it. Unknown and invisible people are absent.
pub(super) async fn names(
    deps: &ShellDeps,
    cx: &Ctx,
    ids: impl IntoIterator<Item = UserId>,
) -> Result<Names, ToolError> {
    let ids: Vec<UserId> = ids.into_iter().collect();
    Ok(deps
        .identity
        .display_names(cx, &ids)
        .await?
        .into_iter()
        .map(|(id, person)| (id, person.display_name))
        .collect())
}

pub(super) fn person_from(names: &Names, id: UserId) -> Value {
    json!({"id":id,"name":names.get(&id).map_or("Unknown person", String::as_str)})
}

/// The person whose name an actor's presentation needs: the user, or the user an agent acts
/// for.
pub(super) fn actor_user(actor: &Actor) -> Option<UserId> {
    match actor {
        Actor::User { user_id } | Actor::Agent { user_id, .. } => Some(*user_id),
        Actor::System { .. } | Actor::Integration { .. } => None,
    }
}

pub(super) async fn subject(
    deps: &ShellDeps,
    cx: &Ctx,
    reference: Option<&str>,
) -> Result<Value, ToolError> {
    let Some(reference) = reference else {
        return Ok(Value::Null);
    };
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx).await?;
    let resolved = deps
        .graph
        .resolve_one(
            &mut tx,
            cx.principal(),
            &reference.parse().map_err(internal)?,
        )
        .await?;
    tx.rollback().await.map_err(internal)?;
    Ok(json!({"ref":reference,"title":resolved.title.unwrap_or_else(|| "Unavailable item".into())}))
}

pub(super) async fn actor(deps: &ShellDeps, cx: &Ctx, actor: &Actor) -> Result<Value, ToolError> {
    let names = names(deps, cx, actor_user(actor)).await?;
    actor_with(deps, cx, &names, actor).await
}

/// [`actor`] with the names read ahead for a whole page.
pub(super) async fn actor_with(
    deps: &ShellDeps,
    cx: &Ctx,
    names: &Names,
    actor: &Actor,
) -> Result<Value, ToolError> {
    match actor {
        Actor::Agent { user_id, agent } => {
            let source = subject(deps, cx, Some(&agent.reference.to_string())).await?;
            Ok(
                json!({"kind":"agent","ref":agent.reference,"name":source["title"],"on_behalf_of":person_from(names,*user_id)}),
            )
        }
        Actor::User { user_id } => {
            let mut value = person_from(names, *user_id);
            value["kind"] = json!("user");
            Ok(value)
        }
        Actor::System { component, .. } => Ok(json!({"kind":"system","name":component})),
        Actor::Integration { integration, .. } => {
            Ok(json!({"kind":"integration","name":integration}))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use uuid::Uuid;

    fn user(n: u128) -> UserId {
        UserId::from_uuid(Uuid::from_u128(n))
    }

    #[test]
    fn person_from_a_prebuilt_name_map() {
        let names = Names::from([(user(1), "Fictional person".to_owned())]);
        assert_eq!(
            person_from(&names, user(1)),
            json!({"id":user(1),"name":"Fictional person"})
        );
        // The placeholder for an unknown or invisible person is the one the per-row lookup used.
        assert_eq!(
            person_from(&names, user(2)),
            json!({"id":user(2),"name":"Unknown person"})
        );
    }

    #[test]
    fn a_user_actor_names_itself_and_a_system_actor_nobody() {
        assert_eq!(actor_user(&Actor::User { user_id: user(3) }), Some(user(3)));
        assert_eq!(
            actor_user(&Actor::System {
                user_id: user(9),
                component: "digest".into()
            }),
            None
        );
    }
}
