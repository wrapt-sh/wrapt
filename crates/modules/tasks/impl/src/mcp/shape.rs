//! Compact task results and lossless description windows, measured after JSON escaping.

use std::collections::HashMap;

use schemars::{Schema, json_schema};
use serde_json::{Value, json};
use wrapt_core::{Ctx, ErrorCode, id::UserId};
use wrapt_graph::{LinkDirection, LinkItem};
use wrapt_identity::Identity;
use wrapt_mcp_api::{ToolError, untrusted};
use wrapt_tasks_api::{Task, TaskSummary};

pub(super) const BUDGET: usize = 24_000;

pub(super) fn internal() -> ToolError {
    ToolError::new(ErrorCode::Internal, "internal error")
}

pub(super) fn invalid_cursor() -> ToolError {
    ToolError::new(
        ErrorCode::InvalidQuery,
        "the cursor is invalid or the description changed; restart the read",
    )
}

pub(super) fn too_large() -> ToolError {
    ToolError::new(
        ErrorCode::PayloadTooLarge,
        "task fields exceed the 24,000-character result budget",
    )
}

pub(super) fn chars(value: &Value) -> Result<usize, ToolError> {
    Ok(serde_json::to_string(value)
        .map_err(|_| internal())?
        .chars()
        .count())
}

pub(super) async fn assignee(identity: &Identity, id: Option<UserId>) -> Result<Value, ToolError> {
    let Some(id) = id else {
        return Ok(Value::Null);
    };
    let user = identity.user(id).await?;
    Ok(json!({"id":id,"name":user.map(|u| u.display_name)}))
}

/// Display names by user id, read once per page.
pub(super) type Names = HashMap<UserId, String>;

/// The names of `ids`, in one batched directory read under a system context so that, as
/// with the single-user lookup, who the caller may see does not change a name. Unknown users
/// are absent.
pub(super) async fn names(
    identity: &Identity,
    clock: std::sync::Arc<dyn wrapt_core::time::Clock>,
    ids: impl IntoIterator<Item = UserId>,
) -> Result<Names, ToolError> {
    let ids: Vec<UserId> = ids.into_iter().collect();
    let cx = Ctx::system("mcp.tasks", clock);
    Ok(identity
        .display_names(&cx, &ids)
        .await?
        .into_iter()
        .map(|(id, person)| (id, person.display_name))
        .collect())
}

pub(super) fn assignee_from(names: &Names, id: Option<UserId>) -> Value {
    let Some(id) = id else {
        return Value::Null;
    };
    json!({"id":id,"name":names.get(&id)})
}

pub(super) fn row(names: &Names, task: &TaskSummary) -> Value {
    json!({
        "key":task.key,"title":task.title,"type":task.type_key,"status":task.status,
        "priority":task.priority,"assignee":assignee_from(names, task.assignee_id),
        "due_date":task.due_date,"labels":task.labels,"parent":task.parent,
        "updated_at":task.updated_at,"version":task.version
    })
}

pub(super) fn link(item: &LinkItem) -> Value {
    let direction = match item.direction {
        LinkDirection::In => "in",
        LinkDirection::Out => "out",
        LinkDirection::Both => "both",
    };
    json!({"kind":item.kind,"direction":direction,"source":item.source,
        "anchor":item.anchor.as_ref().map(ToString::to_string),"created_at":item.created_at,
        "other":{"key":item.other.canonical_ref.to_string(),"title":item.other.title,
            "module":item.other.module,"type":item.other.entity_type,"state":item.other.state.as_str()}})
}

pub(super) async fn task(identity: &Identity, task: &Task) -> Result<Value, ToolError> {
    let mut result = serde_json::to_value(task).map_err(|_| internal())?;
    result["assignee"] = assignee(identity, task.assignee_id).await?;
    // Never rebuild provenance from storage or graph: the service already redacted it.
    if let Some(source) = &task.source
        && let Some(excerpt) = &source.excerpt
    {
        result["source"]["excerpt"] = untrusted::untrusted(&task.key, excerpt);
    }
    result["description_md"] = untrusted::untrusted(&task.key, "");
    Ok(result)
}

fn cursor(task: &Task, offset: usize) -> String {
    format!(
        "d1.{}.{:x}.{offset:x}",
        task.id.as_uuid().simple(),
        task.description_rev
    )
}

/// Cursors hold a UTF-8 byte offset and are bound to the canonical task and description
/// revision. They never grant access: every continuation first re-reads the authorized task.
fn offset(task: &Task, raw: Option<&str>) -> Result<usize, ToolError> {
    let Some(raw) = raw else {
        return Ok(0);
    };
    let prefix = format!(
        "d1.{}.{:x}.",
        task.id.as_uuid().simple(),
        task.description_rev
    );
    let offset = raw
        .strip_prefix(&prefix)
        .and_then(|s| usize::from_str_radix(s, 16).ok())
        .ok_or_else(invalid_cursor)?;
    if offset > task.description_md.len() || !task.description_md.is_char_boundary(offset) {
        return Err(invalid_cursor());
    }
    Ok(offset)
}

/// Compact rows of a task's code links, newest first, at most 20 and at most 8,000
/// characters so the description window keeps its room in the budget.
pub(super) fn code_links(
    links: &[wrapt_tasks_api::CodeLink],
) -> Result<(Vec<Value>, bool), ToolError> {
    const MAX_ROWS: usize = 20;
    const MAX_CHARS: usize = 8_000;
    let mut rows = Vec::new();
    for link in links.iter().take(MAX_ROWS) {
        let title = link
            .title
            .as_deref()
            .map(|t| t.chars().take(200).collect::<String>());
        let row = json!({
            "kind": link.kind, "repo": link.repository.full_name, "number": link.number,
            "branch": link.branch, "title": title, "state": link.state, "closing": link.closing,
            "url": link.url,
            "author": {"login": link.author.login, "name": link.author.user.as_ref().map(|u| u.name.clone())},
        });
        rows.push(row);
    }
    while chars(&json!(rows))? > MAX_CHARS {
        rows.pop();
    }
    let truncated = rows.len() < links.len();
    Ok((rows, truncated))
}

pub(super) fn description(
    mut fields: Value,
    task: &Task,
    raw: Option<&str>,
) -> Result<Value, ToolError> {
    let start = offset(task, raw)?;
    let text = &task.description_md;
    let related_truncated = fields["truncated"].as_bool().unwrap_or(false);
    let mut envelope = |end: usize| {
        fields["description_md"] = untrusted::untrusted(&task.key, &text[start..end]);
        fields["truncated"] = json!(related_truncated || end < text.len());
        fields["description_cursor"] = if end < text.len() {
            json!(cursor(task, end))
        } else {
            Value::Null
        };
        fields.clone()
    };
    let full = envelope(text.len());
    if chars(&full)? <= BUDGET {
        return Ok(full);
    }
    if chars(&envelope(start))? > BUDGET {
        return Err(too_large());
    }
    let boundaries: Vec<usize> = text[start..]
        .char_indices()
        .map(|(i, _)| start + i)
        .chain(std::iter::once(text.len()))
        .collect();
    let (mut lo, mut hi) = (0, boundaries.len() - 1);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if chars(&envelope(boundaries[mid]))? <= BUDGET {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    if boundaries[lo] == start {
        return Err(too_large());
    }
    Ok(envelope(boundaries[lo]))
}

fn row_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string"},"title":{"type":"string"},"type":{"type":"string"},
        "status":{"type":"string"},"priority":{"type":"string"},
        "assignee":{"type":["object","null"],"properties":{"id":{"type":"string"},"name":{"type":["string","null"]}},"required":["id","name"]},
        "due_date":{"type":["string","null"]},"labels":{"type":"array","items":{"type":"object"}},
        "parent":{"type":["string","null"]},"updated_at":{"type":"string"},"version":{"type":"integer"}
    },"required":["key","title","type","status","priority","assignee","due_date","labels","parent","updated_at","version"],"additionalProperties":false})
}

pub(super) fn search_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "items":{"type":"array","items":row_schema()},
        "next_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"}
    },"required":["items","next_cursor","truncated"],"additionalProperties":false})
}

pub(super) fn get_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string"},"title":{"type":"string"},"version":{"type":"integer"},
        "description_rev":{"type":"integer"},"description_md":untrusted::schema(),
        "description_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"},
        "source":{"type":["object","null"],"properties":{
            "ref":{"type":"string"},"excerpt":{"anyOf":[untrusted::schema(),{"type":"null"}]}
        }},
        "sub_tasks":{"type":"array","items":{"type":"object","properties":{
            "key":{"type":"string"},"title":{"type":"string"},"status":{"type":"string"}
        },"required":["key","title","status"]}},
        "relations":{"type":"array","items":{"type":"object"}},
        "links":{"type":"array","maxItems":50,"items":{"type":"object"}},
        "code_links":{"type":"array","maxItems":20,"items":{"type":"object","properties":{
            "kind":{"enum":["pr","branch"]},"repo":{"type":"string"},"number":{"type":["integer","null"]},
            "branch":{"type":["string","null"]},"title":{"type":["string","null"]},
            "state":{"type":"string"},"closing":{"type":"boolean"},"url":{"type":"string"},
            "author":{"type":"object","properties":{"login":{"type":["string","null"]},"name":{"type":["string","null"]}}}
        }}},
        "code_links_truncated":{"type":"boolean"},
        "attached_notes":{"type":"array","items":{"type":"object"}}
    },"required":["key","title","version","description_rev","description_md","description_cursor","truncated","sub_tasks","relations","links","code_links","attached_notes"]})
}

pub(super) fn branch_schema() -> Schema {
    json_schema!({"type":"object","properties":{"key":{"type":"string"},"branch":{"type":"string"}},
        "required":["key","branch"],"additionalProperties":false})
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
    fn assignee_from_a_prebuilt_name_map() {
        let names = Names::from([(user(1), "Fictional person".to_owned())]);
        assert_eq!(assignee_from(&names, None), Value::Null);
        assert_eq!(
            assignee_from(&names, Some(user(1))),
            json!({"id":user(1),"name":"Fictional person"})
        );
        // An unknown user keeps its id with a null name, as the per-row lookup did.
        assert_eq!(
            assignee_from(&names, Some(user(2))),
            json!({"id":user(2),"name":null})
        );
    }
}
