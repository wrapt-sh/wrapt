//! Root-only control relay and bounded, independently reconnecting daemon sessions.

use crate::{
    Error,
    agent::Handle,
    protocol::{self, ControlMessage},
    socket::{self, LineReader, MAX_LINE_BYTES},
};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::Path;
use tokio::io::{AsyncWrite, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

/// Bridge stdin and stdout to control.sock until either side closes.
///
/// # Errors
/// Returns an error if not root (Linux), the daemon is absent or a line exceeds 1 MiB.
pub fn run(run_dir: &Path) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    if !socket::is_root() {
        return Err(Error::Message("relay must run as root".into()));
    }
    let stream = std::os::unix::net::UnixStream::connect(run_dir.join("control.sock"))?;
    let incoming = stream.try_clone()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let copy_tx = tx.clone();
    std::thread::spawn(move || {
        let result = copy_lines(std::io::stdin().lock(), stream);
        let _ = copy_tx.send(result);
    });
    std::thread::spawn(move || {
        let result = copy_lines(std::io::BufReader::new(incoming), std::io::stdout().lock());
        let _ = tx.send(result);
    });
    rx.recv()
        .map_err(|_| Error::Message("relay bridge ended".into()))??;
    Ok(())
}

fn copy_lines(mut read: impl BufRead, mut write: impl Write) -> std::io::Result<()> {
    let mut line = Vec::new();
    loop {
        let data = read.fill_buf()?;
        if data.is_empty() {
            if !line.is_empty() {
                write.write_all(&line)?;
                write.write_all(b"\n")?;
                write.flush()?;
            }
            return Ok(());
        }
        let end = data.iter().position(|b| *b == b'\n');
        let take = end.unwrap_or(data.len());
        if line.len() + take > MAX_LINE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "relay line exceeds 1 MiB",
            ));
        }
        line.extend_from_slice(&data[..take]);
        read.consume(take + usize::from(end.is_some()));
        if end.is_some() {
            write.write_all(&line)?;
            write.write_all(b"\n")?;
            write.flush()?;
            line.clear();
        }
    }
}

pub(crate) async fn session(
    stream: UnixStream,
    handle: Handle,
    mut outgoing: mpsc::Receiver<Value>,
    mut deltas: mpsc::Receiver<Value>,
) -> Result<(), Error> {
    let (read, mut write) = stream.into_split();
    let mut reader = LineReader::new(BufReader::new(read));
    let mut hello = json!({"t":"hello","boot_id":handle.boot_id(),"version":env!("CARGO_PKG_VERSION"),"driver":handle.state.status().driver,"capabilities":[crate::library_skills::CAPABILITY,crate::harness::CAPABILITY,crate::credentials::CAPABILITY_REFRESH,crate::steps::START_FROM_CAPABILITY,crate::driver::CAPABILITY_MODEL_CONTROLS,crate::driver::CAPABILITY_PLAN_MODE,crate::driver::CAPABILITY_OPENCODE,crate::driver::CAPABILITY_OPENCODE_CONSOLE,crate::git_status::CAPABILITY,crate::uploads::CAPABILITY,crate::driver::CAPABILITY_CONTEXT,crate::driver::CAPABILITY_EFFORT_DEFAULT]});
    if let Some(generation) = handle.generation() {
        hello["generation"] = generation.into();
    }
    socket::write_json(&mut write, &hello).await?;
    handle.reconnected().await;
    let mut changed = handle.outbox.subscribe();
    let mut cursor = 0;
    loop {
        changed.borrow_and_update();
        let pending = handle.outbox.after(cursor);
        if let Some((last, _)) = pending.last() {
            let last = *last;
            send_events(&mut write, pending.into_iter().map(|(_, v)| v).collect()).await?;
            cursor = last;
        }
        tokio::select! {
            line=reader.next_line()=>{
                let bytes=match line {Ok(Some(bytes))=>bytes,Ok(None)=>return Ok(()),Err(e)=>{tracing::warn!("relay line refused");return Err(e.into());}};
                let Ok(input)=protocol::decode_control(&bytes) else {tracing::warn!("malformed relay message ignored");continue;};
                match input {
                    ControlMessage::HelloAck{..}=>{},
                    ControlMessage::Binding{binding,repo_urls}=>handle.bind(binding,repo_urls).await,
                    ControlMessage::Commands{commands}=>handle.commands(commands).await,
                    ControlMessage::Delivered{event_ids}=>handle.outbox.delivered(&event_ids),
                    ControlMessage::Ping=>socket::write_json(&mut write,&json!({"t":"pong"})).await?,
                    ControlMessage::Deferred(message)=>handle.deferred(message),
                    ControlMessage::Seat{delivery}=>handle.seats().input(crate::seat::Input::Delivery(delivery)).await,
                    ControlMessage::SeatUnavailable{reason}=>handle.seats().input(crate::seat::Input::Unavailable(reason)).await,
                    ControlMessage::WriteBackAck{id,result}=>handle.seats().input(crate::seat::Input::Ack(id,result)).await,
                    ControlMessage::Credentials{request,delivery}=>handle.credentials().input(crate::credentials::Input::Delivery(Box::new(delivery),request)).await,
                    ControlMessage::CredentialsUnavailable{request,reason}=>handle.credentials().input(crate::credentials::Input::Unavailable(reason,request)).await,
                    ControlMessage::Unknown(t)=>tracing::debug!(message_type=%t.chars().take(100).collect::<String>(),"unknown relay type ignored"),
                    ControlMessage::Shutdown{deadline_ms}=>handle.shutdown_request(deadline_ms).await,
                }
            },
            _=changed.changed()=>{},
            Some(message)=outgoing.recv()=>{
                if message["t"] == "stopped" {send_events(&mut write, handle.outbox.pending()).await?;}
                socket::write_json(&mut write,&message).await?;
            },
            Some(delta)=deltas.recv()=>send_events(&mut write,vec![delta]).await?,
        }
    }
}

async fn send_events(
    write: &mut (impl AsyncWrite + Unpin),
    events: Vec<Value>,
) -> std::io::Result<()> {
    let mut batch = Vec::new();
    let mut bytes = 26;
    for event in events {
        let size = serde_json::to_vec(&event)?.len() + 1;
        if !batch.is_empty() && (batch.len() == 100 || bytes + size > MAX_LINE_BYTES) {
            socket::write_json(write, &json!({"t":"events","events":batch})).await?;
            batch.clear();
            bytes = 26;
        }
        bytes += size;
        batch.push(event);
    }
    if !batch.is_empty() {
        socket::write_json(write, &json!({"t":"events","events":batch})).await?;
    }
    Ok(())
}
