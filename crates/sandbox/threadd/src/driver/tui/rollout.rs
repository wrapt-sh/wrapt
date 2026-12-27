//! Minimal turn lifecycle reader pinned to codex-cli 0.163.0 (AG5 ROLLOUT_SHAPES).
//! No messages are retained. Partial lines and open turns always veto notify-based idleness.
use crate::Error;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

pub(super) struct Rollout {
    file: tokio::fs::File,
    offset: u64,
    partial: Vec<u8>,
    session: String,
    open: Option<Option<String>>,
    completed: bool,
    invalid: bool,
}
impl Rollout {
    pub async fn open(path: &std::path::Path, session: &str) -> Result<Self, Error> {
        Ok(Self {
            file: tokio::fs::File::open(path).await?,
            offset: 0,
            partial: Vec::new(),
            session: session.into(),
            open: None,
            completed: false,
            invalid: false,
        })
    }
    pub async fn refresh(&mut self) -> Result<(), Error> {
        if self.invalid {
            return Err(Error::Message("invalid Codex rollout record".into()));
        }
        if self.file.metadata().await?.len() < self.offset {
            self.file.seek(std::io::SeekFrom::Start(0)).await?;
            self.offset = 0;
            self.partial.clear();
            self.open = None;
            self.completed = false;
        }
        let mut buffer = vec![0_u8; 16384];
        loop {
            let n = self.file.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            self.offset += n as u64;
            for byte in &buffer[..n] {
                if *byte == b'\n' {
                    let line = std::mem::take(&mut self.partial);
                    if !line.is_empty() {
                        self.record(&line)?;
                    }
                } else {
                    if self.partial.len() >= crate::socket::MAX_LINE_BYTES {
                        self.invalid = true;
                        return Err(Error::Message("Codex rollout line too large".into()));
                    }
                    self.partial.push(*byte);
                }
            }
        }
        Ok(())
    }
    pub fn idle(&self, notified: bool) -> bool {
        self.partial.is_empty() && self.open.is_none() && (self.completed || notified)
    }
    fn record(&mut self, line: &[u8]) -> Result<(), Error> {
        let r: Value = serde_json::from_slice(line).map_err(|_| {
            self.invalid = true;
            Error::Message("invalid Codex rollout record".into())
        })?;
        if r["type"] != "event_msg" {
            return Ok(());
        }
        let p = &r["payload"];
        if p["thread_id"].as_str().is_some_and(|id| id != self.session) {
            return Ok(());
        }
        let turn = p["turn_id"].as_str().map(str::to_owned);
        match p["type"].as_str() {
            Some("task_started") => {
                self.open = Some(turn);
                self.completed = false;
            }
            Some("item_completed") if p["item"]["type"] == "UserMessage" => {
                // Some UserMessage records omit turn_id; keep the task_started identity.
                if turn.is_some() || self.open.is_none() {
                    self.open = Some(turn);
                }
                self.completed = false;
            }
            Some("task_complete") => {
                let matches = self
                    .open
                    .as_ref()
                    .is_none_or(|open| open.is_none() || open == &turn);
                if matches {
                    self.open = None;
                    self.completed = true;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
