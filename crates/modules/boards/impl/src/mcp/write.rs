//! Boards write tools: the service applies the policy order of ADR-0103 (token policy, then the
//! board's agent policy); these only parse, call and shape the answer.

use super::{LateBoardsTools, args, shape};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use wrapt_boards_api::{
    AgentBatch, AgentEditOutcome, AgentEditStatus, AgentRevertOutcome, AgentUpdate,
    AgentWriteOptions, ArrangeItems, CreateAgentBoard, FitFrame, PlaceItem,
};
use wrapt_mcp_api::{Access, Outcome, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};

#[derive(Clone, Copy)]
enum Write {
    Create,
    Add,
    Update,
    Arrange,
    Place,
    Fit,
    Revert,
}

impl Write {
    const fn name(self) -> &'static str {
        match self {
            Self::Create => "boards.create_board",
            Self::Add => "boards.add_items",
            Self::Update => "boards.update_items",
            Self::Arrange => "boards.arrange_items",
            Self::Place => "boards.place_item",
            Self::Fit => "boards.fit_frame",
            Self::Revert => "boards.revert_edit",
        }
    }
}

fn outcome_of(status: AgentEditStatus) -> Outcome {
    match status {
        AgentEditStatus::Applied => Outcome::Applied,
        AgentEditStatus::Proposed => Outcome::Proposed,
        AgentEditStatus::Recorded => Outcome::Recorded,
    }
}

/// Moves the call's own fields out of the arguments: what remains is the service's input.
fn split(mut args: Value) -> Result<(Map<String, Value>, AgentWriteOptions), ToolError> {
    let Value::Object(map) = &mut args else {
        return Err(shape::invalid("arguments must be an object"));
    };
    let key = match map.remove("idempotency_key") {
        Some(Value::String(k)) if (1..=200).contains(&k.chars().count()) => k,
        _ => {
            return Err(shape::invalid(
                "idempotency_key is required (1 to 200 characters)",
            ));
        }
    };
    let confidence = match map.remove("confidence") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_f64()
                .filter(|c| (0.0..=1.0).contains(c))
                .ok_or_else(|| shape::invalid("confidence must be between 0 and 1"))?,
        ),
    };
    let options = AgentWriteOptions {
        idempotency_key: Some(key),
        confidence,
    };
    Ok((std::mem::take(map), options))
}

fn parse<T: serde::de::DeserializeOwned>(map: Map<String, Value>) -> Result<T, ToolError> {
    serde_json::from_value(Value::Object(map)).map_err(|e| {
        shape::invalid(&format!(
            "invalid Boards arguments: {}",
            e.to_string().chars().take(200).collect::<String>()
        ))
    })
}

fn take_key(map: &mut Map<String, Value>) -> Result<String, ToolError> {
    match map.remove("key") {
        Some(Value::String(k)) => Ok(k),
        _ => Err(shape::invalid("key is required")),
    }
}

fn edit_output(key: &str, outcome: &AgentEditOutcome) -> Result<ToolOutput, ToolError> {
    let mut value = serde_json::to_value(outcome).map_err(|_| shape::internal())?;
    value["ref"] = json!(key);
    review_url(&mut value);
    Ok(ToolOutput::with_outcome(value, outcome_of(outcome.status)))
}

fn review_url(value: &mut Value) {
    if value["status"] == "proposed"
        && let Some(proposal) = value["proposal"].as_str()
    {
        value["review_url"] = json!(format!("/review/{proposal}"));
    }
}

fn revert_output(key: &str, outcome: &AgentRevertOutcome) -> Result<ToolOutput, ToolError> {
    let mut value = serde_json::to_value(outcome).map_err(|_| shape::internal())?;
    value["ref"] = json!(key);
    Ok(ToolOutput::with_outcome(value, outcome_of(outcome.status)))
}

async fn run(late: &LateBoardsTools, kind: Write, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let agent = late.agent()?;
    let cx = &call.cx;
    let (mut map, options) = split(call.args)?;
    match kind {
        Write::Create => {
            let input: CreateAgentBoard = parse(map)?;
            let done = agent
                .create_board(cx, input, options)
                .await
                .map_err(shape::error)?;
            let mut value = serde_json::to_value(&done).map_err(|_| shape::internal())?;
            review_url(&mut value);
            Ok(ToolOutput::with_outcome(value, outcome_of(done.status)))
        }
        Write::Add => {
            let key = take_key(&mut map)?;
            let batch: AgentBatch = parse(map)?;
            let done = agent
                .add_items(cx, &key, batch, options)
                .await
                .map_err(shape::error)?;
            edit_output(&key, &done)
        }
        Write::Update => {
            let key = take_key(&mut map)?;
            let update: AgentUpdate = parse(map)?;
            let done = agent
                .update_items(cx, &key, update, options)
                .await
                .map_err(shape::error)?;
            edit_output(&key, &done)
        }
        Write::Arrange => {
            let key = take_key(&mut map)?;
            let call: ArrangeItems = parse(map)?;
            let done = agent
                .arrange_items(cx, &key, call, options)
                .await
                .map_err(shape::error)?;
            edit_output(&key, &done)
        }
        Write::Place => {
            let key = take_key(&mut map)?;
            let call: PlaceItem = parse(map)?;
            let done = agent
                .place_item(cx, &key, call, options)
                .await
                .map_err(shape::error)?;
            edit_output(&key, &done)
        }
        Write::Fit => {
            let key = take_key(&mut map)?;
            let call: FitFrame = parse(map)?;
            let done = agent
                .fit_frame(cx, &key, call, options)
                .await
                .map_err(shape::error)?;
            edit_output(&key, &done)
        }
        Write::Revert => {
            let key = take_key(&mut map)?;
            let Some(Value::String(token)) = map.remove("revert_token") else {
                return Err(shape::invalid("revert_token is required"));
            };
            if !map.is_empty() && !(map.len() == 1 && map.contains_key("reason")) {
                return Err(shape::invalid("invalid Boards arguments"));
            }
            let done = agent
                .revert_edit(cx, &key, &token, options)
                .await
                .map_err(shape::error)?;
            revert_output(&key, &done)
        }
    }
}

type Definition = (&'static str, &'static str, fn() -> schemars::Schema);

pub(super) fn specs(late: &LateBoardsTools) -> Vec<ToolSpec> {
    [
        Write::Create,
        Write::Add,
        Write::Update,
        Write::Arrange,
        Write::Place,
        Write::Fit,
        Write::Revert,
    ]
        .into_iter()
        .map(|kind| {
            let (title, description, input): Definition = match kind {
                Write::Create => ("Create board", "create, board, template, whiteboard. Create a board, blank or from template (built-in id or company B-n), with up to 20 first items as in boards.add_items. Follows your write policy: created, proposed for review, or recorded. The board is restricted to the person you act for until they share it. Reuse idempotency_key only for the identical request.", args::create_board),
                Write::Add => ("Add board items", "add, items, board, sticky, text, shape, card, frame, connector, table, stroke, embed, file. Add up to 20 items (48 KB) in one batch. Units: pixels at 100% zoom; origin is the board's top-left, x right, y down; children of a frame (p) use frame-relative coordinates. Give x and y together, or neither and set layout {near: item or frame id, grid:{cols,gap}}. Temporary ids tmp:<name> link connectors (c.a, c.b) and frames (p). Colours (s.fill, s.stroke, s.color): gray, light_yellow, yellow, orange, light_green, green, dark_green, cyan, light_pink, pink, violet, red, light_blue, blue, dark_blue, black, theme tokens (ink, muted, accent, good, warn, bad), none or #hex. d: ref_card {ref:\"T-12\"}, card {title, body}, table {cells}, stroke {pts, bw, bh}, embed {url}, file {file}; kind limits: see the d and s schemas. Applied, proposed or recorded by policy; the result has real ids, hashes (use as expect) and revert_token. Reuse idempotency_key only for the identical request.", args::add_items),
                Write::Update => ("Update board items", "update, items, board, move, resize, restyle, text. Patch up to 20 items by id: x, y, w, h (pixels at 100%, origin top-left, frame children relative; a stroke is scaled to w and h), r degrees, p frame id or null, text Markdown, s and d merge by key (null removes; the merged d must stay valid for its kind, a table replaces cells whole), tags (replaces the list), z front or back. Every patch needs expect, the hash from boards.read_items or a write result; a stale hash refuses the whole batch with 409 and the current state. Colours: sticky palette names (gray, yellow, blue, ...), theme tokens, none or #hex. Reuse idempotency_key only for the identical request.", args::update_items),
                Write::Arrange => ("Arrange board items", "arrange, layout, grid, column, row, align, tidy, items, board. Lay out up to 20 items you read, in the order given, anchored at the top-left of their bounding box: layout {grid:{cols,gap}} (cells of the largest item), {column:{gap}} or {row:{gap}}; gap in pixels at 100% (default 16), frame children keep their frame. Every item needs expect, the hash from boards.read_items; a stale hash refuses the whole call with 409 and the current state. Locked items are skipped and listed in skipped. The server computes the positions, so an identical retry replays. Applied, proposed or recorded by policy; the result has revert_token. Never deletes. Reuse idempotency_key only for the identical request.", args::arrange_items),
                Write::Place => ("Place board item", "place, next to, beside, above, below, left, right, move, item, board. Move one item you read next to another: near is the other item's id, side right, left, above or below, gap in pixels at 100% (default 16). It moves along that side until it overlaps nothing. item needs expect, the hash from boards.read_items; a stale hash refuses the call with 409 and the current state. A locked item is refused. Applied, proposed or recorded by policy; the result has revert_token. Reuse idempotency_key only for the identical request.", args::place_item),
                Write::Fit => ("Fit frame to children", "frame, fit, resize, padding, children, board. Resize a frame to the union of its children plus padding (pixels at 100%, default 24). Give frame and every child (at most 19, each with expect, the hash from boards.read_items): children use frame-relative coordinates, so they are rebased in the same batch and keep their place on the board. A frame without children, a locked frame or child, or a child missing from the list is refused; a stale hash refuses the whole call with 409 and the current state. Applied, proposed or recorded by policy; revert_token restores the frame and the children. Reuse idempotency_key only for the identical request.", args::fit_frame),
                Write::Revert => ("Revert board edit", "revert, undo, board, agent, edit. Undo one batch with the revert_token of its result: your own source's only. Restores fields people have not changed since and removes items the batch added that are untouched; anything people changed is listed as conflicts and left alone. direct and review write policies revert directly; record_only records without changing the board; deny refuses. A repeated undo answers already_reverted. Reuse idempotency_key only for the identical request.", args::revert_edit),
            };
            let late = late.clone();
            ToolSpec {
                name: kind.name(),
                title,
                description,
                toolset: Toolset::BoardsWrite,
                access: Access::Write,
                scopes: &["boards:write"],
                data_classes: &[],
                external_channel: false,
                untrusted_output: true,
                run_scoped: false,
                input,
                output: args::write_output,
                always_load: false,
                expensive: false,
                handler: Arc::new(move |call| {
                    let late = late.clone();
                    Box::pin(async move { run(&late, kind, call).await })
                }),
            }
        })
        .collect()
}
