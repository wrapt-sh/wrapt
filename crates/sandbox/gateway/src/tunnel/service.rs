use super::{
    ResponseStream, TunnelRegistry,
    registry::Entry,
    streams::{SEGMENT_BYTES, StreamError, StreamSlot},
};
use crate::lock;
use futures_util::stream;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tonic::{Request, Response, Status, Streaming};
use wrapt_tunnel_api::{
    TunnelIdentity, identity_from_cert_der,
    proto::{self, Chunk, ControlMsg, chunk, control_msg, tunnel_server::Tunnel},
    timing::{ACCESS_CHECK_TIMEOUT, HEARTBEAT_MISSED_LIMIT},
};

/// Tonic service. Mount only on a server configured with mandatory client-CA verification.
#[derive(Clone)]
pub struct TunnelService {
    registry: TunnelRegistry,
}
impl TunnelService {
    /// Connects the transport service to the shared registry.
    #[must_use]
    pub fn new(registry: TunnelRegistry) -> Self {
        Self { registry }
    }
}

fn peer<T>(request: &Request<T>) -> Result<TunnelIdentity, Status> {
    let certificates = request
        .peer_certs()
        .ok_or_else(|| Status::unauthenticated("client certificate required"))?;
    let certificate = certificates
        .first()
        .ok_or_else(|| Status::unauthenticated("client certificate required"))?;
    identity_from_cert_der(certificate.as_ref())
        .map_err(|_| Status::unauthenticated("invalid tunnel certificate identity"))
}

fn refused(code: &str) -> Response<ResponseStream<ControlMsg>> {
    Response::new(Box::pin(tokio_stream::iter([Ok(ControlMsg {
        msg: Some(control_msg::Msg::Error(proto::Error {
            code: code.into(),
            message: "Tunnel refused".into(),
        })),
    })])))
}

#[tonic::async_trait]
impl Tunnel for TunnelService {
    type ControlStream = ResponseStream<ControlMsg>;
    type DataStream = ResponseStream<Chunk>;

    async fn control(
        &self,
        request: Request<Streaming<ControlMsg>>,
    ) -> Result<Response<Self::ControlStream>, Status> {
        let identity = peer(&request)?;
        if self.registry.stopped() {
            return Err(Status::unavailable("gateway shutting down"));
        }
        let mut incoming = request.into_inner();
        let first = tokio::time::timeout(ACCESS_CHECK_TIMEOUT, incoming.message())
            .await
            .map_err(|_| Status::deadline_exceeded("Hello timeout"))??;
        let Some(ControlMsg {
            msg: Some(control_msg::Msg::Hello(hello)),
        }) = first
        else {
            return Ok(refused("hello_required"));
        };
        if hello.sandbox_id != identity.sandbox_id
            || hello.thread_key != identity.thread_key
            || hello.machine_id != identity.machine_id
        {
            return Ok(refused("identity_mismatch"));
        }
        let registration = self.registry.registration(&identity.sandbox_id).await;
        if self.registry.stopped() {
            return Err(Status::unavailable("gateway shutting down"));
        }
        if let Err(error) = self.registry.validate(&identity).await {
            let code = match error {
                crate::core::CoreError::Conflict => "stale_machine",
                crate::core::CoreError::NotFound => "not_found",
                _ => "unavailable",
            };
            return Ok(refused(code));
        }
        if self.registry.stopped() {
            return Err(Status::unavailable("gateway shutting down"));
        }
        let (tx, rx) = mpsc::channel(128);
        let (entry, renew) = self.registry.register(identity, tx);
        drop(registration);
        let registry = self.registry.clone();
        let running = entry.clone();
        tokio::spawn(async move {
            control_loop(registry, running, incoming, renew).await;
        });
        let guard = ControlGuard {
            registry: self.registry.clone(),
            entry,
        };
        let output = stream::unfold((rx, guard), |(mut rx, guard)| async move {
            let message = tokio::select! {biased;
                value=rx.recv()=>value,
                ()=guard.entry.stop.cancelled()=>None,
            };
            message.map(|message| (message, (rx, guard)))
        });
        Ok(Response::new(Box::pin(output)))
    }

    async fn data(
        &self,
        request: Request<Streaming<Chunk>>,
    ) -> Result<Response<Self::DataStream>, Status> {
        let identity = peer(&request)?;
        let entry = self.registry.peer_entry(&identity)?;
        let mut incoming = request.into_inner();
        let first = tokio::select! {
            ()=entry.stop.cancelled()=>return Err(Status::unavailable("tunnel_closed")),
            result=tokio::time::timeout(ACCESS_CHECK_TIMEOUT,incoming.message())=>result.map_err(|_|Status::deadline_exceeded("Open timeout"))??,
        };
        let Some(Chunk {
            msg: Some(chunk::Msg::Open(open)),
        }) = first
        else {
            return Err(Status::invalid_argument("Data must start with Open"));
        };
        if entry.stop.is_cancelled() {
            return Err(Status::unavailable("tunnel_closed"));
        }
        if open.kind == i32::from(proto::StreamKind::Recording) {
            if open.stream_id & (1 << 63) == 0 {
                return Err(Status::invalid_argument(
                    "recording id must have high bit set",
                ));
            }
            let metadata = open
                .recording
                .ok_or_else(|| Status::invalid_argument("recording metadata required"))?;
            return Ok(Response::new(super::recordings::serve(
                self.registry.clone(),
                entry,
                metadata,
                incoming,
            )));
        }
        if open.stream_id & (1 << 63) != 0 || open.recording.is_some() {
            return Err(Status::invalid_argument(
                "invalid gateway stream id/metadata",
            ));
        }
        let slot = lock(&entry.streams)
            .get(&open.stream_id)
            .cloned()
            .ok_or_else(|| Status::permission_denied("unknown stream"))?;
        if open.kind != i32::from(slot.kind) {
            return Err(Status::invalid_argument("stream kind mismatch"));
        }
        let input = lock(&slot.input)
            .take()
            .ok_or_else(|| Status::already_exists("stream already attached"))?;
        let reader_entry = entry.clone();
        let reader_slot = slot.clone();
        let id = open.stream_id;
        tokio::spawn(async move {
            receive_data(reader_entry, reader_slot, id, incoming).await;
        });
        let guard = DataGuard { entry, slot, id };
        let output = stream::unfold(
            (input, guard, false),
            |(mut input, guard, ended)| async move {
                if ended {
                    return None;
                }
                let next = tokio::select! {biased;
                    ()=guard.slot.stop.cancelled()=>{
                        let outcome=*guard.slot.exit.borrow();
                        match outcome {
                            Some(Ok(code))=>Ok(Chunk{msg:Some(chunk::Msg::End(proto::End{code}))}),
                            Some(Err(StreamError::TunnelClosed))=>Err(Status::unavailable("tunnel_closed")),
                            _=>Ok(Chunk{msg:Some(chunk::Msg::End(proto::End{code:1}))}),
                        }
                    }
                    value=input.recv()=>match value {
                        Some(bytes)=>Ok(Chunk{msg:Some(chunk::Msg::Data(bytes.to_vec()))}),
                        None=>Ok(Chunk{msg:Some(chunk::Msg::End(proto::End{code:0}))}),
                    }
                };
                let ended = !matches!(
                    &next,
                    Ok(Chunk {
                        msg: Some(chunk::Msg::Data(_))
                    })
                );
                Some((next, (input, guard, ended)))
            },
        );
        Ok(Response::new(Box::pin(output)))
    }
}

struct ControlGuard {
    registry: TunnelRegistry,
    entry: Arc<Entry>,
}
impl Drop for ControlGuard {
    fn drop(&mut self) {
        self.registry.remove(&self.entry);
    }
}
struct DataGuard {
    entry: Arc<Entry>,
    slot: Arc<StreamSlot>,
    id: u64,
}
impl Drop for DataGuard {
    fn drop(&mut self) {
        self.entry.finish_stream(self.id, Err(StreamError::Closed));
    }
}

async fn receive_data(
    entry: Arc<Entry>,
    slot: Arc<StreamSlot>,
    id: u64,
    mut incoming: Streaming<Chunk>,
) {
    let outcome=async {
        loop {
            let message=tokio::select! {
                ()=slot.stop.cancelled()=>return Err(slot.error()),
                message=incoming.message()=>message.map_err(|_|StreamError::Closed)?,
            };
            match message.and_then(|chunk|chunk.msg) {
                Some(chunk::Msg::Data(bytes))=>{
                    for segment in bytes.chunks(SEGMENT_BYTES) {
                        tokio::select! {
                            ()=slot.stop.cancelled()=>return Err(slot.error()),
                            result=slot.output.send(bytes::Bytes::copy_from_slice(segment))=>result.map_err(|_|StreamError::Closed)?,
                        }
                    }
                }
                Some(chunk::Msg::End(end))=>return Ok(end.code),
                None=>return Err(StreamError::Closed),
                Some(chunk::Msg::Open(_))=>return Err(StreamError::Protocol),
            }
        }
    }.await;
    entry.finish_stream(id, outcome);
}

async fn control_loop(
    registry: TunnelRegistry,
    entry: Arc<Entry>,
    mut incoming: Streaming<ControlMsg>,
    renew: mpsc::Receiver<()>,
) {
    let maintenance = registry.clone();
    let checked = entry.clone();
    let maintenance = tokio::spawn(async move {
        maintenance.maintain(checked, renew).await;
    });
    let ports = registry.clone();
    let reported = entry.clone();
    let ports = tokio::spawn(async move {
        ports.forward_ports(reported).await;
    });
    let period = registry.timings().heartbeat_interval;
    let mut tick = tokio::time::interval_at(Instant::now() + period, period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut deadline = Instant::now() + period * HEARTBEAT_MISSED_LIMIT;
    let mut authorization = entry.authorized.subscribe();
    let mut seq = 0_u64;
    loop {
        let authorized_until = *authorization.borrow_and_update();
        tokio::select! {
            ()=entry.stop.cancelled()=>break,
            ()=tokio::time::sleep_until(deadline)=>{entry.reject("heartbeat_timeout");break;}
            ()=tokio::time::sleep_until(authorized_until)=>{entry.reject("unavailable");break;}
            _=authorization.changed()=>{}
            _=tick.tick()=>{
                seq=seq.wrapping_add(1);
                if entry.emit(control_msg::Msg::Heartbeat(proto::Heartbeat{seq})).is_err(){break;}
            }
            message=incoming.message()=>{
                let Ok(Some(message))=message else {break;};
                match message.msg {
                    Some(control_msg::Msg::Heartbeat(_))=>deadline=Instant::now()+period*HEARTBEAT_MISSED_LIMIT,
                    Some(control_msg::Msg::Status(status))=>{entry.snapshot.send_modify(|snapshot|snapshot.status=status);registry.changed();}
                    Some(control_msg::Msg::Ports(ports))=>{
                        entry.snapshot.send_modify(|snapshot|snapshot.ports=ports.clone());
                        entry.ports.send_replace(Some(ports));registry.changed();
                    }
                    Some(control_msg::Msg::StreamExit(exit))=>entry.finish_stream(exit.stream_id,Ok(exit.code)),
                    Some(control_msg::Msg::Selected(selected))=>{
                        // Only the one viewer of that stream learns its window.
                        if let Some(slot)=lock(&entry.streams).get(&selected.stream_id) {
                            slot.selected.send_replace(Some(selected.window));
                        }
                    }
                    Some(control_msg::Msg::RenewCert(_))=>{let _=entry.renew.try_send(());}
                    Some(control_msg::Msg::Error(_))=>break,
                    _=>{}
                }
            }
        }
    }
    registry.remove(&entry);
    let _ = maintenance.await;
    let _ = ports.await;
}
