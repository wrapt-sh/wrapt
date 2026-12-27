//! A loopback SMTP dialogue with deterministic cancellation gates.
#![allow(clippy::unwrap_used, dead_code)]

use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub enum Reply {
    Line(&'static str),
    Delayed(Duration, &'static str),
    Held(CancellationToken, &'static str),
    Never,
    Close,
}

impl Reply {
    async fn write(&self, stream: &mut tokio::net::tcp::OwnedWriteHalf) -> io::Result<bool> {
        let line = match self {
            Self::Line(line) => line,
            Self::Delayed(delay, line) => {
                tokio::time::sleep(*delay).await;
                line
            }
            Self::Held(gate, line) => {
                gate.cancelled().await;
                line
            }
            Self::Never => return std::future::pending().await,
            Self::Close => return Ok(false),
        };
        stream.write_all(line.as_bytes()).await?;
        stream.write_all(b"\r\n").await?;
        Ok(true)
    }
}

#[derive(Clone)]
pub struct Dialogue {
    pub close_after_greeting: bool,
    pub mail: Reply,
    pub recipient: Reply,
    pub data: Reply,
    pub quit: Reply,
}

impl Default for Dialogue {
    fn default() -> Self {
        Self {
            close_after_greeting: false,
            mail: Reply::Line("250 2.1.0 sender ok"),
            recipient: Reply::Line("250 2.1.5 recipient ok"),
            data: Reply::Line("250 2.0.0 Ok: queued as ABC123"),
            quit: Reply::Line("221 goodbye"),
        }
    }
}

#[derive(Default)]
struct CommandCounts {
    mail: AtomicUsize,
    quit: AtomicUsize,
}

pub struct SmtpServer {
    pub address: SocketAddr,
    accepted: Arc<AtomicUsize>,
    data_received: Arc<Semaphore>,
    commands: Arc<CommandCounts>,
    task: JoinHandle<()>,
}

impl SmtpServer {
    pub async fn start(dialogues: Vec<Dialogue>) -> Self {
        assert!(!dialogues.is_empty());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let data_received = Arc::new(Semaphore::new(0));
        let commands = Arc::new(CommandCounts::default());
        let counter = accepted.clone();
        let received = data_received.clone();
        let recorded = commands.clone();
        let task = tokio::spawn(async move {
            let mut scripts = VecDeque::from(dialogues);
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    connection = listener.accept() => {
                        let Ok((stream, _)) = connection else { break; };
                        counter.fetch_add(1, Ordering::SeqCst);
                        let script = if scripts.len() > 1 { scripts.pop_front().unwrap() } else { scripts[0].clone() };
                        let received = received.clone();
                        let recorded = recorded.clone();
                        connections.spawn(async move { let _ = converse(stream, script, received, recorded).await; });
                    }
                    Some(result) = connections.join_next(), if !connections.is_empty() => { result.unwrap(); }
                }
            }
        });
        Self {
            address,
            accepted,
            data_received,
            commands,
            task,
        }
    }

    pub fn connections(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    pub fn mail_commands(&self) -> usize {
        self.commands.mail.load(Ordering::SeqCst)
    }

    pub fn quit_commands(&self) -> usize {
        self.commands.quit.load(Ordering::SeqCst)
    }

    pub async fn wait_for_data(&self) {
        tokio::time::timeout(Duration::from_secs(5), self.data_received.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
    }
}

impl Drop for SmtpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn converse(
    stream: TcpStream,
    script: Dialogue,
    received: Arc<Semaphore>,
    commands: Arc<CommandCounts>,
) -> io::Result<()> {
    let (read, mut write) = stream.into_split();
    write.write_all(b"220 smtp.wrapt.example ESMTP\r\n").await?;
    if script.close_after_greeting {
        return Ok(());
    }
    let mut lines = BufReader::new(read).lines();
    let mut in_data = false;
    while let Some(line) = lines.next_line().await? {
        if in_data {
            if line == "." {
                received.add_permits(1);
                if !script.data.write(&mut write).await? {
                    break;
                }
                in_data = false;
            }
        } else if line.starts_with("EHLO ") || line.starts_with("HELO ") {
            write.write_all(b"250 smtp.wrapt.example\r\n").await?;
        } else if line.starts_with("MAIL FROM:") {
            commands.mail.fetch_add(1, Ordering::SeqCst);
            if !script.mail.write(&mut write).await? {
                break;
            }
        } else if line.starts_with("RCPT TO:") {
            if !script.recipient.write(&mut write).await? {
                break;
            }
        } else if line == "DATA" {
            write.write_all(b"354 end with a dot\r\n").await?;
            in_data = true;
        } else if line == "QUIT" {
            commands.quit.fetch_add(1, Ordering::SeqCst);
            script.quit.write(&mut write).await?;
            break;
        } else if line == "RSET" || line == "NOOP" {
            write.write_all(b"250 ok\r\n").await?;
        } else {
            write.write_all(b"500 unexpected command\r\n").await?;
        }
    }
    Ok(())
}
