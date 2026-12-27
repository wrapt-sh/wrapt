//! Compact Notes output and serialized character accounting (MCP2 R6).

use std::{collections::HashMap, sync::Arc};

use crate::service::Failure;
use schemars::{Schema, json_schema};
use serde_json::{Value, json};
use wrapt_core::{Ctx, ErrorCode, id::UserId, time::Clock};
use wrapt_identity::Identity;
use wrapt_mcp_api::{ToolError, untrusted};

pub(super) const BUDGET: usize = 24_000;

pub(super) fn unavailable() -> ToolError {
    ToolError::new(ErrorCode::ServiceUnavailable, "Notes is not available yet")
}
pub(super) fn internal() -> ToolError {
    ToolError::new(ErrorCode::Internal, "internal error")
}
pub(super) fn invalid(message: &str) -> ToolError {
    ToolError::new(ErrorCode::ValidationFailed, message)
}
pub(super) fn too_large() -> ToolError {
    ToolError::new(
        ErrorCode::PayloadTooLarge,
        "note fields exceed the 24,000-character result budget",
    )
}
pub(super) fn error(error: Failure) -> ToolError {
    wrapt_notes_api::NotesError::from(error).into()
}
/// Display names by user id, read once per page.
pub(super) type Names = HashMap<UserId, String>;

/// The names of `ids` in one batched directory read under a system context, so that, as with
/// the single-user lookup, who the caller may see does not change a name. Unknown users are
/// absent.
pub(super) async fn names(
    identity: &Identity,
    clock: Arc<dyn Clock>,
    ids: impl IntoIterator<Item = UserId>,
) -> Result<Names, ToolError> {
    let ids: Vec<UserId> = ids.into_iter().collect();
    let cx = Ctx::system("mcp.notes", clock);
    Ok(identity
        .display_names(&cx, &ids)
        .await?
        .into_iter()
        .map(|(id, person)| (id, person.display_name))
        .collect())
}

pub(super) fn person(names: &Names, id: UserId) -> Value {
    json!({"id":id,"name":names.get(&id)})
}
pub(super) fn chars(value: &Value) -> Result<usize, ToolError> {
    Ok(serde_json::to_string(value)
        .map_err(|_| internal())?
        .chars()
        .count())
}

pub(super) fn search_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "items":{"type":"array","items":{"type":"object","properties":{
            "key":{"type":"string"},"title":{"type":"string"},"kind":{"type":"string"},"anchor":{"type":["string","null"]},
            "snippet":{"anyOf":[untrusted::schema(),{"type":"null"}]}
        },"required":["key","title","kind","anchor","snippet"],"additionalProperties":false}},
        "next_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"}
    },"required":["items","next_cursor","truncated"],"additionalProperties":false})
}

pub(super) fn get_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string"},"title":{"type":"string"},"icon":{"type":["string","null"]},
        "space":{"type":"object","properties":{"id":{"type":"string"},"name":{"type":["string","null"]}},"required":["id","name"]},
        "parent":{"type":["string","null"]},"owner":{"type":"object","properties":{"id":{"type":"string"},"name":{"type":["string","null"]}},"required":["id","name"]},
        "policy":{"type":"string"},"data_class":{"type":["string","null"]},"updated_at":{"type":"string"},
        "version":{"type":"integer"},"doc_version":{"type":"integer"},"attached_refs":{"type":"array","items":{"type":"object"}},
        "body":untrusted::schema(),"outline":{"type":"array","items":{"type":"object"}},
        "next_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"},
        "comments":{"type":"object"},"backlinks":{"type":"array","items":{"type":"object"}}
    },"required":["key","title","icon","space","parent","owner","policy","data_class","updated_at","version","doc_version","attached_refs","body","outline","next_cursor","truncated"],"additionalProperties":false})
}

pub(super) fn list_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "items":{"type":"array","items":{"type":"object","properties":{
            "id":{"type":"string"},"ref":{"type":"string"},"name":{"type":"string"},"policy":{"type":"string"},
            "key":{"type":"string"},"title":{"type":"string"},"icon":{"type":["string","null"]},
            "parent":{"type":["string","null"]},"has_children":{"type":"boolean"}
        }}},"next_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"}
    },"required":["items","next_cursor","truncated"],"additionalProperties":false})
}

pub(super) fn link(link: &wrapt_graph::LinkItem) -> Value {
    json!({"key":link.other.canonical_ref.to_string(),"title":link.other.title,"kind":link.kind,"source":link.source,"anchor":link.anchor.as_ref().map(ToString::to_string)})
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use uuid::Uuid;
    use wrapt_core::id::UserId;

    #[test]
    fn person_from_a_prebuilt_name_map() {
        let known = UserId::from_uuid(Uuid::from_u128(1));
        let unknown = UserId::from_uuid(Uuid::from_u128(2));
        let names = Names::from([(known, "Fictional person".to_owned())]);
        assert_eq!(
            person(&names, known),
            json!({"id":known,"name":"Fictional person"})
        );
        // An unknown user keeps its id with a null name, as the per-comment lookup did.
        assert_eq!(person(&names, unknown), json!({"id":unknown,"name":null}));
    }
}
