//! Bounded line reading shared by the server and the host.

use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt},
    sync::mpsc,
};

pub(crate) enum Line {
    /// End of stream with nothing pending.
    Eof,
    /// One line without its newline.
    Complete(Vec<u8>),
    /// The line is longer than the limit. With `drain` the rest was discarded up to the newline;
    /// the bytes read so far (at most `limit`) are returned.
    Over(Vec<u8>),
}

/// Reads one line of at most `limit` bytes. Without `drain`, an overlong line stops the read at
/// once (the caller is about to close); with `drain` the remainder is dropped without being
/// stored, so a diagnostic stream can go on.
pub(crate) async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
    drain: bool,
) -> std::io::Result<Line> {
    let mut line = Vec::new();
    let mut over = false;
    loop {
        let (consumed, done) = {
            let chunk = reader.fill_buf().await?;
            if chunk.is_empty() {
                return Ok(if line.is_empty() && !over {
                    Line::Eof
                } else if over {
                    Line::Over(line)
                } else {
                    Line::Complete(line)
                });
            }
            let newline = chunk.iter().position(|byte| *byte == b'\n');
            let part = &chunk[..newline.unwrap_or(chunk.len())];
            if !over {
                let room = limit.saturating_sub(line.len());
                if part.len() > room {
                    line.extend_from_slice(&part[..room]);
                    over = true;
                } else {
                    line.extend_from_slice(part);
                }
            }
            (
                newline.map_or(chunk.len(), |at| at + 1),
                newline.is_some() || (over && !drain),
            )
        };
        reader.consume(consumed);
        if done {
            return Ok(if over {
                Line::Over(line)
            } else {
                Line::Complete(line)
            });
        }
    }
}

/// Writes each line plus a newline and flushes; ends when the channel closes or a write fails,
/// then shuts the writer down so the peer sees end of input.
pub(crate) async fn write_lines<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut lines: mpsc::Receiver<String>,
) {
    while let Some(line) = lines.recv().await {
        if writer.write_all(line.as_bytes()).await.is_err()
            || writer.write_all(b"\n").await.is_err()
            || writer.flush().await.is_err()
        {
            return;
        }
    }
    let _ = writer.shutdown().await;
}
