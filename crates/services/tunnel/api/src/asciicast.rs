//! Streaming asciicast v2 writer. Keep one writer per recording across chunk boundaries.

use std::{
    collections::BTreeMap,
    io::{self, Write},
    time::Duration,
};

use serde::{Serialize, Serializer, ser::SerializeStruct};

/// The first line of an asciicast v2 recording. `version` is always serialized as 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// Initial terminal width in columns.
    pub width: u32,
    /// Initial terminal height in rows.
    pub height: u32,
    /// Recording start, Unix seconds.
    pub timestamp: i64,
    /// Environment (normally `TERM=xterm-256color`), sorted for deterministic serialization.
    pub env: BTreeMap<String, String>,
    /// Thread, window and pane label.
    pub title: String,
}

impl Serialize for Header {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut header = serializer.serialize_struct("Header", 6)?;
        header.serialize_field("version", &2)?;
        header.serialize_field("width", &self.width)?;
        header.serialize_field("height", &self.height)?;
        header.serialize_field("timestamp", &self.timestamp)?;
        header.serialize_field("env", &self.env)?;
        header.serialize_field("title", &self.title)?;
        header.end()
    }
}

/// Writes a header and newline-delimited output, resize and marker events to a byte sink.
///
/// Times are elapsed from the recording start, clamped monotonically and printed with six decimal
/// places. Incomplete UTF-8 is held until the next output call; [`Self::finish`] replaces any final
/// incomplete character. Invalid sequences become U+FFFD rather than being discarded.
pub struct EventWriter<W> {
    writer: W,
    carry: Vec<u8>,
    last: Duration,
}

impl<W: Write> EventWriter<W> {
    /// Writes the header immediately.
    ///
    /// # Errors
    /// Returns a sink write error.
    pub fn new(mut writer: W, header: &Header) -> io::Result<Self> {
        serde_json::to_writer(&mut writer, header)?;
        writer.write_all(b"\n")?;
        Ok(Self {
            writer,
            carry: Vec::new(),
            last: Duration::ZERO,
        })
    }

    /// Writes output, holding an incomplete UTF-8 suffix for the next call.
    ///
    /// # Errors
    /// Returns a sink write error.
    pub fn output(&mut self, at: Duration, bytes: &[u8]) -> io::Result<()> {
        self.last = self.last.max(at);
        let mut input = std::mem::take(&mut self.carry);
        input.extend_from_slice(bytes);
        let mut remaining = input.as_slice();
        let mut text = String::new();
        while !remaining.is_empty() {
            match std::str::from_utf8(remaining) {
                Ok(valid) => {
                    text.push_str(valid);
                    break;
                }
                Err(error) => {
                    let (valid, suffix) = remaining.split_at(error.valid_up_to());
                    // valid_up_to is a UTF-8 boundary; keep this conversion safe.
                    text.push_str(&String::from_utf8_lossy(valid));
                    if let Some(invalid_len) = error.error_len() {
                        text.push('\u{fffd}');
                        remaining = &suffix[invalid_len..];
                    } else {
                        self.carry.extend_from_slice(suffix);
                        break;
                    }
                }
            }
        }
        if !text.is_empty() {
            self.event(self.last, "o", &text)?;
        }
        Ok(())
    }

    /// Writes a terminal resize (`r`) event.
    ///
    /// # Errors
    /// Returns a sink write error.
    pub fn resize(&mut self, at: Duration, width: u32, height: u32) -> io::Result<()> {
        self.event(at, "r", &format!("{width}x{height}"))
    }

    /// Writes a driver-switch, approval or recording-gap marker (`m`).
    ///
    /// # Errors
    /// Returns a sink write error.
    pub fn marker(&mut self, at: Duration, label: &str) -> io::Result<()> {
        self.event(at, "m", label)
    }

    /// Borrows the sink, for example to read completed buffered chunks.
    #[must_use]
    pub fn get_ref(&self) -> &W {
        &self.writer
    }

    /// Mutably borrows the sink so a chunker can drain it without losing UTF-8 or timing state.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Replaces any trailing incomplete character, flushes the sink and returns it.
    ///
    /// # Errors
    /// Returns a sink write or flush error. Call this before ending a recording.
    pub fn finish(mut self) -> io::Result<W> {
        if !self.carry.is_empty() {
            self.carry.clear();
            self.event(self.last, "o", "\u{fffd}")?;
        }
        self.writer.flush()?;
        Ok(self.writer)
    }

    fn event(&mut self, at: Duration, kind: &str, data: &str) -> io::Result<()> {
        self.last = self.last.max(at);
        write!(self.writer, "[{:.6}, \"{kind}\", ", self.last.as_secs_f64())?;
        serde_json::to_writer(&mut self.writer, data)?;
        self.writer.write_all(b"]\n")
    }
}
