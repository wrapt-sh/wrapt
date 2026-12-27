//! `product.impact`: change annotations and their pre/post readouts (ADR-0069, plan DT6 I1). One
//! annotation's readouts, "what moved" for one metric over a range, or the annotations of a range
//! with their default readouts. Every answer goes through [`ImpactService`], which applies the
//! caller's metric read check; changes whose source the caller may not see come back as
//! placeholders without readouts.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_analytics_api::{
    Annotation, AnnotationService, ImpactQuery, ImpactResponse, ImpactService, ListAnnotations,
};
use wrapt_core::{ErrorCode, Timestamp};
use wrapt_mcp_api::{ToolCall, ToolError};

use super::shape;
use crate::service::Service;

/// Annotations whose default readouts one answer carries.
const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    annotation_id: Option<Uuid>,
    metric_key: Option<String>,
    metric_keys: Option<Vec<String>>,
    namespace: Option<String>,
    from: Option<Timestamp>,
    to: Option<Timestamp>,
    limit: Option<u32>,
}

fn invalid(message: &str) -> ToolError {
    ToolError::new(ErrorCode::ValidationFailed, message)
}

/// An annotation without the members that name people or tasks by id.
fn annotation(value: &Annotation) -> Result<Value, ToolError> {
    let mut json = shape::result(value)?;
    if let Value::Object(map) = &mut json {
        map.remove("created_by");
        map.remove("source_entity_id");
        let id = map.remove("id");
        map.insert("annotation_id".to_owned(), id.unwrap_or(Value::Null));
    }
    Ok(json)
}

fn response(value: &ImpactResponse) -> Result<(Value, Value), ToolError> {
    let json = shape::result(value)?;
    Ok((
        json.get("items").cloned().unwrap_or_else(|| json!([])),
        json.get("restricted").cloned().unwrap_or_else(|| json!([])),
    ))
}

pub(super) async fn run(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let args: Args =
        serde_json::from_value(call.args.clone()).map_err(|e| super::parse_error(&e))?;
    let cx = &call.cx;
    let mut out = Map::new();
    if let Some(annotation_id) = args.annotation_id {
        if args.metric_key.is_some() || args.from.is_some() || args.to.is_some() {
            return Err(invalid(
                "annotation_id answers one annotation; metric_key, from and to belong to a range query",
            ));
        }
        let note = AnnotationService::get(service, cx, annotation_id)
            .await
            .map_err(|e| shape::failure(&e))?;
        let answered = ImpactService::query(
            service,
            cx,
            ImpactQuery::ByAnnotation {
                annotation_id,
                metric_keys: args.metric_keys,
            },
        )
        .await
        .map_err(|e| shape::failure(&e))?;
        let (items, restricted) = response(&answered)?;
        out.insert("annotations".to_owned(), json!([annotation(&note)?]));
        out.insert("items".to_owned(), items);
        out.insert("restricted".to_owned(), restricted);
        return Ok(Value::Object(out));
    }
    let (Some(from), Some(to)) = (args.from, args.to) else {
        return Err(invalid(
            "give annotation_id, or from and to (with metric_key to rank what moved)",
        ));
    };
    if args.metric_keys.is_some() {
        return Err(invalid(
            "metric_keys belongs to annotation_id; a range takes one metric_key",
        ));
    }
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(invalid("limit is 1 to 50"));
    }
    let listed = AnnotationService::list(
        service,
        cx,
        ListAnnotations {
            namespace: args.namespace.clone(),
            from: Some(from),
            to: Some(to),
            limit: Some(limit),
            ..ListAnnotations::default()
        },
    )
    .await
    .map_err(|e| shape::failure(&e))?;
    let notes = listed
        .items
        .iter()
        .map(annotation)
        .collect::<Result<Vec<_>, _>>()?;
    out.insert("annotations".to_owned(), Value::Array(notes));
    out.insert("truncated".to_owned(), json!(listed.next_cursor.is_some()));
    if let Some(metric_key) = args.metric_key {
        let answered = ImpactService::query(
            service,
            cx,
            ImpactQuery::WhatMoved {
                metric_key,
                namespace: args.namespace,
                from,
                to,
            },
        )
        .await
        .map_err(|e| shape::failure(&e))?;
        let (items, restricted) = response(&answered)?;
        out.insert("items".to_owned(), items);
        out.insert("restricted".to_owned(), restricted);
        return Ok(Value::Object(out));
    }
    // No metric: each visible annotation's default readouts. A change the caller may not see
    // has none to show.
    let mut items = Vec::new();
    for note in listed.items.iter().filter(|n| !n.restricted) {
        let Ok(answered) = ImpactService::query(
            service,
            cx,
            ImpactQuery::ByAnnotation {
                annotation_id: note.id,
                metric_keys: None,
            },
        )
        .await
        else {
            continue;
        };
        items.extend(
            response(&answered)?
                .0
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
    }
    out.insert("items".to_owned(), Value::Array(items));
    Ok(Value::Object(out))
}
