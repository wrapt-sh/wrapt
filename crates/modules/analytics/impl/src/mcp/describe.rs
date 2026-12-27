//! `product.describe`: events, metrics, one metric or the schema, with owners by name.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics_api::{CatalogService, ListMetrics, MetricSource, MetricStatus};
use wrapt_core::ErrorCode;
use wrapt_core::id::UserId;
use wrapt_identity::DirectoryLookupKey;
use wrapt_mcp_api::{ToolCall, ToolError};

use super::shape;
use crate::service::Service;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    kind: Kind,
    key: Option<String>,
    namespace: Option<String>,
    property: Option<String>,
    q: Option<String>,
    source: Option<MetricSource>,
    status: Option<MetricStatus>,
    tag: Option<String>,
    cursor: Option<String>,
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Events,
    Metrics,
    Metric,
    Schema,
}

/// People by id, as `{handle, name}`; ids the caller cannot see are left out.
async fn owners(service: &Service, call: &ToolCall, ids: &[Uuid]) -> HashMap<Uuid, Value> {
    let keys: Vec<DirectoryLookupKey<'_>> = ids
        .iter()
        .map(|id| DirectoryLookupKey::Id(UserId::from_uuid(*id)))
        .collect();
    if keys.is_empty() {
        return HashMap::new();
    }
    service
        .deps
        .identity
        .directory_lookup(&call.cx, &keys)
        .await
        .map(|entries| {
            entries
                .into_iter()
                .map(|e| {
                    (
                        e.id.as_uuid(),
                        json!({"handle": e.handle, "name": e.display_name}),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn uuid_of(value: &Value) -> Option<Uuid> {
    value.as_str().and_then(|s| s.parse().ok())
}

/// Replaces `owner_id` by `owner`, drops the entity `id` and the row version.
fn name_owner(object: &mut Value, people: &HashMap<Uuid, Value>) {
    let Value::Object(map) = object else { return };
    let owner = map
        .remove("owner_id")
        .as_ref()
        .and_then(uuid_of)
        .and_then(|id| people.get(&id).cloned());
    map.insert("owner".to_owned(), owner.unwrap_or(Value::Null));
    map.remove("id");
    map.remove("version");
}

fn limit_ok(limit: Option<u32>) -> Result<(), ToolError> {
    match limit {
        Some(0) => Err(shape::failure(
            &wrapt_analytics_api::AnalyticsError::Invalid(vec![wrapt_core::FieldError::new(
                "/limit",
                "invalid_limit",
                "limit is 1 to 100",
            )]),
        )),
        _ => Ok(()),
    }
}

pub(super) async fn run(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let args: Args = serde_json::from_value(call.args.clone()).map_err(|e| {
        ToolError::new(
            ErrorCode::ValidationFailed,
            format!("the arguments do not match the input schema: {e}"),
        )
    })?;
    let cx = &call.cx;
    match args.kind {
        Kind::Events => {
            let events = service
                .seen_events(cx, args.namespace.as_deref(), args.property.as_deref())
                .await
                .map_err(|e| shape::failure(&e))?;
            shape::result(&json!({"events": events}))
        }
        Kind::Schema => {
            let list = service.dimensions(cx).map_err(|e| shape::failure(&e))?;
            shape::result(&json!({"dimensions": list.items}))
        }
        Kind::Metrics => {
            limit_ok(args.limit)?;
            let list = CatalogService::list(
                service,
                cx,
                ListMetrics {
                    q: args.q,
                    namespace: args.namespace,
                    source: args.source,
                    status: args.status,
                    tag: args.tag,
                    cursor: args.cursor,
                    limit: args.limit,
                },
            )
            .await
            .map_err(|e| shape::failure(&e))?;
            let ids: Vec<Uuid> = list.items.iter().filter_map(|m| m.owner_id).collect();
            let people = owners(service, call, &ids).await;
            let mut items = serde_json::to_value(&list.items).map_err(|_| shape::internal())?;
            if let Value::Array(rows) = &mut items {
                rows.iter_mut().for_each(|row| name_owner(row, &people));
            }
            shape::result(&json!({"items": items, "next_cursor": list.next_cursor}))
        }
        Kind::Metric => {
            let key = args.key.ok_or_else(|| {
                ToolError::new(
                    ErrorCode::ValidationFailed,
                    "key is required, such as MET-7",
                )
            })?;
            let view = CatalogService::get(service, cx, &key)
                .await
                .map_err(|e| shape::failure(&e))?;
            let mut ids: Vec<Uuid> = view.owner_id.into_iter().collect();
            ids.extend(view.certifications.iter().map(|c| c.user_id));
            let people = owners(service, call, &ids).await;
            let mut value = serde_json::to_value(&view).map_err(|_| shape::internal())?;
            name_owner(&mut value, &people);
            if let Value::Object(map) = &mut value {
                // The YAML and the spec carry the owner as a user id.
                map.remove("yaml");
                if let Some(Value::Object(spec)) = map.get_mut("spec") {
                    spec.remove("owner");
                }
                if let Some(Value::Array(certs)) = map.get_mut("certifications") {
                    for cert in certs {
                        let who = cert
                            .get("user_id")
                            .and_then(uuid_of)
                            .and_then(|id| people.get(&id).cloned());
                        if let Value::Object(c) = cert {
                            c.remove("user_id");
                            c.insert("by".to_owned(), who.unwrap_or(Value::Null));
                        }
                    }
                }
            }
            let usages = service
                .usages(cx, &key)
                .await
                .map(|u| serde_json::to_value(u).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
            value["usages"] = usages.get("items").cloned().unwrap_or_else(|| json!([]));
            shape::result(&value)
        }
    }
}
