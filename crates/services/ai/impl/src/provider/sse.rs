//! Incremental SSE decoding and lossless content accumulation.

use std::{future::ready, pin::Pin};

use bytes::Bytes;
use eventsource_stream::{Event, EventStreamError, Eventsource};
use futures_core::Stream;
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};

use super::{
    ErrorClass, MessageResponse, ProviderError, ProviderStream, ProviderStreamEvent,
    ResponseMetadata,
};

type Events = Pin<Box<dyn Stream<Item = Result<Event, EventStreamError<ProviderError>>> + Send>>;

struct State {
    events: Events,
    accumulator: Accumulator,
    metadata: ResponseMetadata,
    finished: bool,
}

/// Parse bytes with eventsource-stream, retaining ownership of the source for cancellation.
pub(crate) fn parse<S>(source: S, metadata: ResponseMetadata) -> ProviderStream
where
    S: Stream<Item = Result<Bytes, ProviderError>> + Send + 'static,
{
    let state = State {
        events: Box::pin(without_leading_marks(source).eventsource()),
        accumulator: Accumulator::default(),
        metadata: metadata.clone(),
        finished: false,
    };
    let events = stream::unfold(state, |mut state| async move {
        if state.finished {
            return None;
        }
        loop {
            let result = match state.events.next().await {
                Some(Ok(event)) => state.accumulator.event(&event, &state.metadata),
                Some(Err(EventStreamError::Transport(error))) => Err(error),
                Some(Err(_)) | None => Err(protocol(&state.metadata)),
            };
            match result {
                Ok(None) => {}
                Ok(Some(event)) => {
                    state.finished = matches!(event, ProviderStreamEvent::Done(_));
                    return Some((Ok(event), state));
                }
                Err(error) => {
                    state.finished = true;
                    return Some((Err(error), state));
                }
            }
        }
    });
    ProviderStream {
        metadata,
        events: Box::pin(events),
    }
}

/// Leaves out every byte order mark at the start, also one that is cut in two by a chunk.
/// eventsource-stream 0.2.3 panics on a mark there (RUSTSEC-2026-0733), and on the second of two
/// when only the first is gone.
fn without_leading_marks<S>(source: S) -> impl Stream<Item = Result<Bytes, ProviderError>> + Send
where
    S: Stream<Item = Result<Bytes, ProviderError>> + Send,
{
    const MARK: &[u8] = "\u{feff}".as_bytes();
    let mut started = false;
    let mut start = Vec::new();
    source.filter_map(move |chunk| {
        ready(match chunk {
            Ok(bytes) if !started => {
                start.extend_from_slice(&bytes);
                let marks = start
                    .chunks(MARK.len())
                    .take_while(|part| *part == MARK)
                    .count();
                start.drain(..marks * MARK.len());
                // Nothing yet, or the beginning of a mark: wait for the next chunk.
                if MARK.starts_with(&start) {
                    None
                } else {
                    started = true;
                    Some(Ok(Bytes::from(std::mem::take(&mut start))))
                }
            }
            chunk => Some(chunk),
        })
    })
}

fn protocol(metadata: &ResponseMetadata) -> ProviderError {
    ProviderError::with_metadata(ErrorClass::Protocol, None, metadata.clone())
}

#[derive(Default)]
struct Accumulator {
    message: Option<MessageResponse>,
    blocks: Vec<Block>,
}

struct Block {
    value: Value,
    input_json: String,
    stopped: bool,
}

impl Accumulator {
    fn event(
        &mut self,
        event: &Event,
        metadata: &ResponseMetadata,
    ) -> Result<Option<ProviderStreamEvent>, ProviderError> {
        let bad = || protocol(metadata);
        // Pings and future events are ignored without assuming their data has a JSON shape.
        if !matches!(
            event.event.as_str(),
            "message_start"
                | "content_block_start"
                | "content_block_delta"
                | "content_block_stop"
                | "message_delta"
                | "message_stop"
                | "error"
        ) {
            return Ok(None);
        }
        let data: Value = serde_json::from_str(&event.data).map_err(|_| bad())?;
        if event.event == "error" {
            return Err(ProviderError::from_api(None, &data, metadata.clone()));
        }
        if event.event == "message_start" {
            if self.message.is_some() {
                return Err(bad());
            }
            let message: MessageResponse =
                serde_json::from_value(data.get("message").cloned().ok_or_else(bad)?)
                    .map_err(|_| bad())?;
            self.blocks = message
                .content
                .iter()
                .cloned()
                .map(|value| Block {
                    value,
                    input_json: String::new(),
                    stopped: false,
                })
                .collect();
            self.message = Some(message);
            return Ok(None);
        }
        let message = self.message.as_mut().ok_or_else(bad)?;
        match event.event.as_str() {
            "content_block_start" => {
                let index = index(&data).ok_or_else(bad)?;
                if index != self.blocks.len() {
                    return Err(bad());
                }
                let value = data
                    .get("content_block")
                    .filter(|b| b.is_object())
                    .cloned()
                    .ok_or_else(bad)?;
                self.blocks.push(Block {
                    value,
                    input_json: String::new(),
                    stopped: false,
                });
            }
            "content_block_delta" => {
                let block = self
                    .blocks
                    .get_mut(index(&data).ok_or_else(bad)?)
                    .ok_or_else(bad)?;
                if block.stopped {
                    return Err(bad());
                }
                let delta = data.get("delta").ok_or_else(bad)?;
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        let text = delta.get("text").and_then(Value::as_str).ok_or_else(bad)?;
                        append(&mut block.value, "text", text).ok_or_else(bad)?;
                        return Ok(Some(ProviderStreamEvent::TextDelta(text.into())));
                    }
                    Some("thinking_delta") => {
                        append(
                            &mut block.value,
                            "thinking",
                            delta
                                .get("thinking")
                                .and_then(Value::as_str)
                                .ok_or_else(bad)?,
                        )
                        .ok_or_else(bad)?;
                    }
                    Some("signature_delta") => {
                        append(
                            &mut block.value,
                            "signature",
                            delta
                                .get("signature")
                                .and_then(Value::as_str)
                                .ok_or_else(bad)?,
                        )
                        .ok_or_else(bad)?;
                    }
                    Some("input_json_delta") => {
                        block.input_json.push_str(
                            delta
                                .get("partial_json")
                                .and_then(Value::as_str)
                                .ok_or_else(bad)?,
                        );
                    }
                    Some("citations_delta") => {
                        let citation = delta.get("citation").cloned().ok_or_else(bad)?;
                        let citations = block
                            .value
                            .as_object_mut()
                            .ok_or_else(bad)?
                            .entry("citations")
                            .or_insert_with(|| json!([]));
                        citations.as_array_mut().ok_or_else(bad)?.push(citation);
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let block = self
                    .blocks
                    .get_mut(index(&data).ok_or_else(bad)?)
                    .ok_or_else(bad)?;
                if block.stopped {
                    return Err(bad());
                }
                if !block.input_json.is_empty() {
                    block.value["input"] =
                        serde_json::from_str(&block.input_json).map_err(|_| bad())?;
                }
                block.stopped = true;
            }
            "message_delta" => {
                let delta = data
                    .get("delta")
                    .and_then(Value::as_object)
                    .ok_or_else(bad)?;
                if let Some(reason) = delta.get("stop_reason").filter(|v| !v.is_null()) {
                    message.stop_reason =
                        Some(serde_json::from_value(reason.clone()).map_err(|_| bad())?);
                }
                if let Some(sequence) = delta.get("stop_sequence") {
                    message.stop_sequence =
                        serde_json::from_value(sequence.clone()).map_err(|_| bad())?;
                }
                if let Some(details) = delta.get("stop_details") {
                    message.stop_details =
                        serde_json::from_value(details.clone()).map_err(|_| bad())?;
                }
                if let Some(usage) = data.get("usage") {
                    // Deltas contain cumulative counters, not increments. Merge only fields present.
                    let mut merged = serde_json::to_value(&message.usage).map_err(|_| bad())?;
                    merge(&mut merged, usage);
                    message.usage = serde_json::from_value(merged).map_err(|_| bad())?;
                }
            }
            "message_stop" => {
                if message.stop_reason.is_none() || self.blocks.iter().any(|b| !b.stopped) {
                    return Err(bad());
                }
                message.content = self.blocks.drain(..).map(|block| block.value).collect();
                return Ok(Some(ProviderStreamEvent::Done(Box::new(
                    self.message.take().ok_or_else(bad)?,
                ))));
            }
            _ => {}
        }
        Ok(None)
    }
}

fn index(data: &Value) -> Option<usize> {
    usize::try_from(data.get("index")?.as_u64()?).ok()
}

fn append(block: &mut Value, key: &str, delta: &str) -> Option<()> {
    let value = block
        .as_object_mut()?
        .entry(key)
        .or_insert_with(|| json!(""));
    match value {
        Value::String(text) => {
            text.push_str(delta);
            Some(())
        }
        _ => None,
    }
}

fn merge(existing: &mut Value, patch: &Value) {
    if let (Some(existing), Some(patch)) = (existing.as_object_mut(), patch.as_object()) {
        for (key, value) in patch {
            match existing.get_mut(key) {
                Some(old) if old.is_object() && value.is_object() => merge(old, value),
                _ => {
                    existing.insert(key.clone(), value.clone());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[tokio::test]
    async fn arbitrary_byte_boundaries_multibyte_text_and_cumulative_usage() {
        let events = [
            (
                "message_start",
                json!({"message":{"id":"msg_sample","model":"claude-opus-5-5","content":[],
                "usage":{"input_tokens":12,"cache_read_input_tokens":6,"server_tool_use":{"web_search_requests":1}}}}),
            ),
            (
                "content_block_start",
                json!({"index":0,"content_block":{"type":"text","text":""}}),
            ),
            (
                "content_block_delta",
                json!({"index":0,"delta":{"type":"text_delta","text":"fictional café ☕"}}),
            ),
            ("content_block_stop", json!({"index":0})),
            (
                "message_delta",
                json!({"delta":{},"usage":{"output_tokens":2}}),
            ),
            (
                "message_delta",
                json!({"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}),
            ),
            ("message_stop", json!({})),
        ];
        let body = events
            .iter()
            .map(|(event, value)| format!("event: {event}\r\ndata: {value}\r\n\r\n"))
            .collect::<String>();
        let bytes = body
            .bytes()
            .map(|b| Ok(Bytes::from(vec![b])))
            .collect::<Vec<_>>();
        let mut parsed = parse(stream::iter(bytes), ResponseMetadata::default());
        assert_eq!(
            parsed.next().await.unwrap().unwrap(),
            ProviderStreamEvent::TextDelta("fictional café ☕".into())
        );
        let ProviderStreamEvent::Done(message) = parsed.next().await.unwrap().unwrap() else {
            panic!("expected done")
        };
        assert_eq!(message.text(), "fictional café ☕");
        assert_eq!(message.usage.input_tokens, 12);
        assert_eq!(message.usage.cache_read_input_tokens, 6);
        assert_eq!(message.usage.output_tokens, 5);
        assert_eq!(message.usage.server_tool_use.web_search_requests, 1);
        assert!(parsed.next().await.is_none());
    }

    #[tokio::test]
    async fn byte_order_marks_at_the_start_are_left_out() {
        let answer = "event: message_start\ndata: {\"message\":{\"id\":\"msg_sample\",\"model\":\"claude-opus-5-5\",\"content\":[],\"usage\":{\"input_tokens\":1}}}\n\n\
                      event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                      event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"\u{feff}ok\"}}\n\n";
        for marks in ["\u{feff}", "\u{feff}\u{feff}"] {
            let body = format!("{marks}{answer}").into_bytes();
            // Whole, byte by byte, and cut inside a mark.
            for size in [body.len(), 1, 2, 4] {
                let chunks: Vec<_> = body
                    .chunks(size)
                    .map(|part| Ok(Bytes::copy_from_slice(part)))
                    .collect();
                let mut parsed = parse(stream::iter(chunks), ResponseMetadata::default());
                assert_eq!(
                    parsed.next().await.unwrap().unwrap(),
                    ProviderStreamEvent::TextDelta("\u{feff}ok".into()),
                    "{} marks in chunks of {size}",
                    marks.chars().count()
                );
            }
        }
    }

    #[tokio::test]
    async fn an_answer_of_a_byte_order_mark_alone_is_an_error() {
        for body in ["\u{feff}".as_bytes(), &"\u{feff}".as_bytes()[..2]] {
            let chunks = [Ok(Bytes::copy_from_slice(body))];
            let mut parsed = parse(stream::iter(chunks), ResponseMetadata::default());
            assert!(parsed.next().await.unwrap().is_err());
            assert!(parsed.next().await.is_none());
        }
    }
}
