//! The `runner.v1` stdio server: serves a `Runner` over JSON-RPC lines (ADR-0117 section 2).
//!
//! One reader loop decodes frames; every request runs in its own task, and a single writer task
//! owns the output so frames never interleave. Relay lines are notifications (`guest.line`,
//! `guest.eof`, `guest.close`). Nothing but frames is ever written to the output.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncRead, AsyncWrite, BufReader},
    sync::{mpsc, oneshot},
    task::{AbortHandle, JoinSet},
};
use wrapt_runner_api::{
    GuestSession, MAX_LINE_BYTES, Runner,
    protocol::{
        ALREADY_INITIALIZED, ClaimParams, CreateWorkspaceParams, DeleteSnapshotParams,
        DeleteWorkspaceParams, Frame, GuestLineParams, GuestOpenParams, GuestOpenResult,
        GuestSessionParams, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, InitializeParams,
        InitializeResult, Instanced, MAX_FRAME_BYTES, METHOD_ATTACH, METHOD_CAPABILITIES,
        METHOD_CLAIM, METHOD_CONFORMANCE_NEW_INSTANCE, METHOD_CONFORMANCE_PUBLISH_CHANNEL_IMAGE,
        METHOD_CONFORMANCE_READ_DATA_FILE, METHOD_CONFORMANCE_READ_RUNTIME_FILE,
        METHOD_CONFORMANCE_RESTORE_CHANNEL_IMAGES, METHOD_CONFORMANCE_SNAPSHOT_FILES,
        METHOD_CONFORMANCE_WORKSPACE_FILES, METHOD_CONFORMANCE_WRITE_DATA_FILE,
        METHOD_CREATE_WORKSPACE, METHOD_DELETE_SNAPSHOT, METHOD_DELETE_WORKSPACE, METHOD_DETACH,
        METHOD_GUEST_CLOSE, METHOD_GUEST_EOF, METHOD_GUEST_LINE, METHOD_GUEST_OPEN,
        METHOD_INITIALIZE, METHOD_INVENTORY, METHOD_NOT_FOUND, METHOD_PUT_RUNTIME_FILE,
        METHOD_REMOVE_RUNTIME_FILES, METHOD_SNAPSHOT, METHOD_TERMINATE, MachineWorkspaceParams,
        NOT_INITIALIZED, NewInstanceResult, NoParams, PROTOCOL_VERSION, PublishChannelImageParams,
        PutRuntimeFileParams, ReadDataFileParams, ReadRuntimeFileParams, RemoveRuntimeFilesParams,
        RpcError, SnapshotFilesParams, SnapshotParams, TerminateParams, WorkspaceFilesParams,
        WriteDataFileParams, file_tree_to_wire, parse_frame, rpc_error_from,
        unsupported_protocol_error,
    },
    provider::SandboxError,
};

use crate::framing::{Line, read_line, write_lines};

/// Knobs for `serve_io`; tests override the supported versions.
#[derive(Clone, Debug)]
pub struct ServeOptions {
    /// The protocol versions this server speaks.
    pub supported_versions: Vec<u32>,
    /// Reported as `name` in the `initialize` result.
    pub name: String,
    /// Reported as `version` in the `initialize` result.
    pub version: String,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            supported_versions: vec![PROTOCOL_VERSION],
            name: "wrapt-runner".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

type Factory = dyn Fn(&InitializeParams) -> Result<Arc<dyn Runner>, SandboxError> + Send + Sync;

/// Serves `runner.v1` on this process's stdin and stdout until stdin closes. The factory is
/// called once for `initialize` and again for each `conformance.new_instance`, with the same
/// parameters.
pub async fn serve_stdio<F, R>(factory: F) -> io::Result<()>
where
    F: Fn(&InitializeParams) -> Result<R, SandboxError> + Send + Sync + 'static,
    R: Runner + 'static,
{
    serve_io(
        factory,
        tokio::io::stdin(),
        tokio::io::stdout(),
        ServeOptions::default(),
    )
    .await
}

/// Serves `runner.v1` over any pair of streams. Returns `Ok` when the reader reaches its end
/// after in-flight requests finished, and an `InvalidData` error after a protocol violation
/// (the peer was answered first when the line carried an id).
pub async fn serve_io<F, R, Rd, Wr>(
    factory: F,
    reader: Rd,
    writer: Wr,
    options: ServeOptions,
) -> io::Result<()>
where
    F: Fn(&InitializeParams) -> Result<R, SandboxError> + Send + Sync + 'static,
    R: Runner + 'static,
    Rd: AsyncRead + Send + Unpin + 'static,
    Wr: AsyncWrite + Send + Unpin + 'static,
{
    let factory: Arc<Factory> =
        Arc::new(move |params| factory(params).map(|runner| Arc::new(runner) as Arc<dyn Runner>));
    let (out, lines) = mpsc::channel::<String>(256);
    let writer_task = tokio::spawn(write_lines(writer, lines));
    let server = Arc::new(Server {
        factory,
        options,
        out,
        state: Mutex::new(State::default()),
    });
    let outcome = server.read_loop(BufReader::new(reader)).await;
    // Close the relay sessions, let the writer drain, and end.
    server.close_all_sessions();
    drop(server);
    let _ = writer_task.await;
    outcome
}

#[derive(Default)]
struct State {
    init: Option<Initialized>,
    sessions: HashMap<String, Session>,
    next_session: u64,
}

struct Initialized {
    params: InitializeParams,
    /// Instance 0 is the one `initialize` created.
    instances: Vec<Arc<dyn Runner>>,
    conformance: bool,
}

struct Session {
    /// Lets the pump start once the `guest.open` answer is queued.
    release: Option<oneshot::Sender<()>>,
    /// The queue to this session's input worker, which alone waits on the guest. `None` after
    /// the host half-closed the input.
    tx: Option<mpsc::UnboundedSender<String>>,
    worker: AbortHandle,
    pump: AbortHandle,
}

struct Server {
    factory: Arc<Factory>,
    options: ServeOptions,
    out: mpsc::Sender<String>,
    state: Mutex<State>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn invalid_params() -> RpcError {
    RpcError::new(INVALID_PARAMS, "invalid params")
}

fn from_sandbox(error: &SandboxError) -> RpcError {
    rpc_error_from(error)
}

fn to_result<T: Serialize>(value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|_| RpcError::new(INTERNAL_ERROR, "result not encodable"))
}

/// Params of a request, plus its `instance` tag. Absent params are an empty object.
fn params_of<T: DeserializeOwned>(params: Value) -> Result<(T, Option<u32>), RpcError> {
    let params = if params.is_null() { json!({}) } else { params };
    // Errors never echo the input: params can carry secrets.
    serde_json::from_value::<Instanced<T>>(params)
        .map(|wrapped| (wrapped.params, wrapped.instance))
        .map_err(|_| invalid_params())
}

impl Server {
    async fn send(&self, frame: Frame) {
        let line = match frame.to_line() {
            Ok(line) => line,
            Err(_) => match (Frame::Response {
                id: match &frame {
                    Frame::Response { id, .. } => id.clone(),
                    _ => None,
                },
                outcome: Err(RpcError::new(INTERNAL_ERROR, "frame too large")),
            })
            .to_line()
            {
                Ok(line) => line,
                Err(_) => return,
            },
        };
        let _ = self.out.send(line).await;
    }

    async fn read_loop<R: AsyncBufRead + Unpin>(self: &Arc<Self>, mut reader: R) -> io::Result<()> {
        let mut in_flight: JoinSet<()> = JoinSet::new();
        let outcome = loop {
            // Reap finished request tasks as we go.
            while in_flight.try_join_next().is_some() {}
            let line = match read_line(&mut reader, MAX_FRAME_BYTES, false).await {
                Ok(Line::Complete(line)) => line,
                Ok(Line::Eof) | Err(_) => break Ok(()),
                Ok(Line::Over(_)) => {
                    self.send(Frame::Response {
                        id: None,
                        outcome: Err(RpcError::new(INVALID_REQUEST, "frame exceeds 4 MiB")),
                    })
                    .await;
                    break Err(protocol_violation());
                }
            };
            let frame = match parse_frame(&line) {
                Ok(frame) => frame,
                Err(error) => {
                    self.send(error.into_response()).await;
                    break Err(protocol_violation());
                }
            };
            match frame {
                Frame::Request { id, method, params } => {
                    if method == METHOD_INITIALIZE {
                        let outcome = self.initialize(params);
                        self.send(Frame::Response {
                            id: Some(id),
                            outcome,
                        })
                        .await;
                    } else if lock(&self.state).init.is_none() {
                        // Decided when the request is accepted, so a pipelined `initialize`
                        // cannot overtake it.
                        self.send(Frame::Response {
                            id: Some(id),
                            outcome: Err(RpcError::new(NOT_INITIALIZED, "initialize first")),
                        })
                        .await;
                    } else {
                        let server = Arc::clone(self);
                        in_flight.spawn(async move {
                            let outcome = server.dispatch(&method, params).await;
                            let opened = (method == METHOD_GUEST_OPEN)
                                .then(|| {
                                    outcome
                                        .as_ref()
                                        .ok()
                                        .and_then(|result| result.get("session"))
                                        .and_then(Value::as_str)
                                        .map(str::to_owned)
                                })
                                .flatten();
                            server
                                .send(Frame::Response {
                                    id: Some(id),
                                    outcome,
                                })
                                .await;
                            // The answer is queued: the guest's output may follow it now.
                            if let Some(session) = opened {
                                server.release_session(&session);
                            }
                        });
                    }
                }
                Frame::Notification { method, params } => {
                    self.notification(&method, params).await;
                }
                // A runner sends requests, never expects answers; ignore stray responses.
                Frame::Response { .. } => {}
            }
        };
        if outcome.is_ok() {
            while in_flight.join_next().await.is_some() {}
        } else {
            in_flight.abort_all();
        }
        outcome
    }

    fn initialize(&self, params: Value) -> Result<Value, RpcError> {
        let mut state = lock(&self.state);
        if state.init.is_some() {
            return Err(RpcError::new(
                ALREADY_INITIALIZED,
                "initialize was already called",
            ));
        }
        let params: InitializeParams =
            serde_json::from_value(params).map_err(|_| invalid_params())?;
        let version = self
            .options
            .supported_versions
            .iter()
            .copied()
            .filter(|version| params.protocol_versions.contains(version))
            .max()
            .ok_or_else(|| unsupported_protocol_error(&self.options.supported_versions))?;
        let runner = (self.factory)(&params).map_err(|error| from_sandbox(&error))?;
        let conformance = params.conformance && runner.probes().is_some();
        let result = InitializeResult {
            protocol_version: version,
            name: self.options.name.clone(),
            version: self.options.version.clone(),
            capabilities: runner.capabilities(),
            conformance,
        };
        state.init = Some(Initialized {
            params,
            instances: vec![runner],
            conformance,
        });
        to_result(&result)
    }

    fn runner(
        &self,
        instance: Option<u32>,
        conformance: bool,
    ) -> Result<Arc<dyn Runner>, RpcError> {
        let state = lock(&self.state);
        let init = state
            .init
            .as_ref()
            .ok_or_else(|| RpcError::new(NOT_INITIALIZED, "initialize first"))?;
        if conformance && !init.conformance {
            return Err(RpcError::new(METHOD_NOT_FOUND, "method not found"));
        }
        init.instances
            .get(instance.unwrap_or(0) as usize)
            .cloned()
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "unknown instance"))
    }

    async fn dispatch(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, RpcError> {
        if lock(&self.state).init.is_none() {
            return Err(RpcError::new(NOT_INITIALIZED, "initialize first"));
        }
        if method.starts_with("conformance.") {
            return self.conformance(method, params).await;
        }
        macro_rules! call {
            ($params:ty, |$runner:ident, $p:ident| $body:expr) => {{
                let ($p, instance) = params_of::<$params>(params)?;
                let $runner = self.runner(instance, false)?;
                let result = $body.await.map_err(|error| from_sandbox(&error))?;
                to_result(&result)
            }};
        }
        match method {
            METHOD_CAPABILITIES => {
                let (NoParams {}, instance) = params_of(params)?;
                to_result(&self.runner(instance, false)?.capabilities())
            }
            METHOD_CLAIM => call!(ClaimParams, |r, p| r.claim(&p.req)),
            METHOD_CREATE_WORKSPACE => {
                call!(CreateWorkspaceParams, |r, p| r.create_workspace(&p.req))
            }
            METHOD_ATTACH => call!(MachineWorkspaceParams, |r, p| r.attach(&p.m, &p.ws)),
            METHOD_DETACH => call!(MachineWorkspaceParams, |r, p| r.detach(&p.m, &p.ws)),
            METHOD_TERMINATE => call!(TerminateParams, |r, p| r.terminate(&p.m)),
            METHOD_SNAPSHOT => call!(SnapshotParams, |r, p| r.snapshot(&p.ws, &p.token)),
            METHOD_DELETE_WORKSPACE => {
                call!(DeleteWorkspaceParams, |r, p| r.delete_workspace(&p.ws))
            }
            METHOD_DELETE_SNAPSHOT => call!(DeleteSnapshotParams, |r, p| r.delete_snapshot(&p.s)),
            METHOD_INVENTORY => call!(NoParams, |r, _p| r.inventory()),
            METHOD_PUT_RUNTIME_FILE => {
                let (p, instance) = params_of::<PutRuntimeFileParams>(params)?;
                let runner = self.runner(instance, false)?;
                let file = p.f.into_file().map_err(|error| from_sandbox(&error))?;
                runner
                    .put_runtime_file(&p.m, file)
                    .await
                    .map_err(|error| from_sandbox(&error))?;
                Ok(Value::Null)
            }
            METHOD_REMOVE_RUNTIME_FILES => call!(RemoveRuntimeFilesParams, |r, p| {
                r.remove_runtime_files(&p.m, &p.paths)
            }),
            METHOD_GUEST_OPEN => {
                let (p, instance) = params_of::<GuestOpenParams>(params)?;
                let runner = self.runner(instance, false)?;
                let session = runner
                    .open(&p.machine)
                    .await
                    .map_err(|error| from_sandbox(&error))?;
                let id = self.register_session(session);
                to_result(&GuestOpenResult { session: id })
            }
            _ => Err(RpcError::new(METHOD_NOT_FOUND, "method not found")),
        }
    }

    async fn conformance(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        // Not served (or not offered): the same answer whatever the params.
        self.runner(None, true)?;
        macro_rules! probe {
            ($params:ty, |$probes:ident, $p:ident| $body:expr) => {{
                let ($p, instance) = params_of::<$params>(params)?;
                let runner = self.runner(instance, true)?;
                let $probes = runner
                    .probes()
                    .ok_or_else(|| RpcError::new(METHOD_NOT_FOUND, "method not found"))?;
                let result = $body.await.map_err(|error| from_sandbox(&error))?;
                to_result(&result)
            }};
        }
        match method {
            METHOD_CONFORMANCE_WRITE_DATA_FILE => probe!(WriteDataFileParams, |x, p| {
                x.write_data_file(&p.machine, &p.rel_path, &p.bytes.0)
            }),
            METHOD_CONFORMANCE_READ_DATA_FILE => probe!(ReadDataFileParams, |x, p| async {
                x.read_data_file(&p.machine, &p.rel_path)
                    .await
                    .map(|bytes| bytes.map(wrapt_runner_api::protocol::Bytes))
            }),
            METHOD_CONFORMANCE_READ_RUNTIME_FILE => {
                probe!(ReadRuntimeFileParams, |x, p| async {
                    x.read_runtime_file(&p.machine, &p.path)
                        .await
                        .map(|bytes| bytes.map(wrapt_runner_api::protocol::Bytes))
                })
            }
            METHOD_CONFORMANCE_WORKSPACE_FILES => probe!(WorkspaceFilesParams, |x, p| async {
                x.workspace_files(&p.ws).await.map(file_tree_to_wire)
            }),
            METHOD_CONFORMANCE_SNAPSHOT_FILES => probe!(SnapshotFilesParams, |x, p| async {
                x.snapshot_files(&p.snap).await.map(file_tree_to_wire)
            }),
            METHOD_CONFORMANCE_PUBLISH_CHANNEL_IMAGE => {
                probe!(PublishChannelImageParams, |x, p| x
                    .publish_channel_image(p.channel))
            }
            METHOD_CONFORMANCE_RESTORE_CHANNEL_IMAGES => {
                probe!(NoParams, |x, _p| x.restore_channel_images())
            }
            METHOD_CONFORMANCE_NEW_INSTANCE => {
                let (NoParams {}, _) = params_of(params)?;
                self.runner(None, true)?;
                let init_params = {
                    let state = lock(&self.state);
                    state.init.as_ref().map(|init| init.params.clone())
                };
                let init_params = init_params
                    .ok_or_else(|| RpcError::new(NOT_INITIALIZED, "initialize first"))?;
                let runner = (self.factory)(&init_params).map_err(|error| from_sandbox(&error))?;
                let mut state = lock(&self.state);
                let init = state
                    .init
                    .as_mut()
                    .ok_or_else(|| RpcError::new(NOT_INITIALIZED, "initialize first"))?;
                init.instances.push(runner);
                let instance = u32::try_from(init.instances.len() - 1)
                    .map_err(|_| RpcError::new(INTERNAL_ERROR, "too many instances"))?;
                to_result(&NewInstanceResult { instance })
            }
            _ => Err(RpcError::new(METHOD_NOT_FOUND, "method not found")),
        }
    }

    /// Stores the session and starts the task that forwards the guest's lines to the host.
    fn register_session(self: &Arc<Self>, session: GuestSession) -> String {
        let GuestSession { tx, mut rx } = session;
        // Input goes through a queue and a worker of its own, so the reader loop never waits on
        // a guest that stopped reading.
        let (queue, mut queued) = mpsc::unbounded_channel::<String>();
        let worker = tokio::spawn(async move {
            while let Some(line) = queued.recv().await {
                if tx.send(line).await.is_err() {
                    break;
                }
            }
        });
        let id = {
            let mut state = lock(&self.state);
            state.next_session += 1;
            format!("s{}", state.next_session)
        };
        let server = Arc::clone(self);
        let session_id = id.clone();
        let (release, released) = oneshot::channel::<()>();
        let pump = tokio::spawn(async move {
            if released.await.is_err() {
                return;
            }
            while let Some(line) = rx.recv().await {
                server
                    .send(Frame::Notification {
                        method: METHOD_GUEST_LINE.into(),
                        params: json!({"session": session_id, "line": line}),
                    })
                    .await;
            }
            // The guest ended (EOF or a transport error): tell the host, then forget it.
            if let Some(ended) = lock(&server.state).sessions.remove(&session_id) {
                ended.worker.abort();
            }
            server
                .send(Frame::Notification {
                    method: METHOD_GUEST_CLOSE.into(),
                    params: json!({"session": session_id}),
                })
                .await;
        });
        lock(&self.state).sessions.insert(
            id.clone(),
            Session {
                release: Some(release),
                tx: Some(queue),
                worker: worker.abort_handle(),
                pump: pump.abort_handle(),
            },
        );
        id
    }

    async fn notification(&self, method: &str, params: Value) {
        match method {
            METHOD_GUEST_LINE => {
                let Ok(GuestLineParams { session, line }) = serde_json::from_value(params) else {
                    return;
                };
                if line.len() > MAX_LINE_BYTES {
                    // A relay line the runner contract cannot carry: end that session.
                    self.close_session(&session);
                    return;
                }
                let tx = lock(&self.state)
                    .sessions
                    .get(&session)
                    .and_then(|session| session.tx.clone());
                if let Some(tx) = tx {
                    // In order; a closed guest simply drops the line.
                    let _ = tx.send(line);
                }
            }
            METHOD_GUEST_EOF => {
                if let Ok(GuestSessionParams { session }) = serde_json::from_value(params)
                    && let Some(session) = lock(&self.state).sessions.get_mut(&session)
                {
                    session.tx = None;
                }
            }
            METHOD_GUEST_CLOSE => {
                if let Ok(GuestSessionParams { session }) = serde_json::from_value(params) {
                    self.close_session(&session);
                }
            }
            _ => {}
        }
    }

    fn release_session(&self, id: &str) {
        let release = lock(&self.state)
            .sessions
            .get_mut(id)
            .and_then(|session| session.release.take());
        if let Some(release) = release {
            let _ = release.send(());
        }
    }

    fn close_session(&self, id: &str) {
        if let Some(session) = lock(&self.state).sessions.remove(id) {
            session.worker.abort();
            session.pump.abort();
        }
    }

    fn close_all_sessions(&self) {
        let sessions = std::mem::take(&mut lock(&self.state).sessions);
        for session in sessions.into_values() {
            session.worker.abort();
            session.pump.abort();
        }
    }
}

fn protocol_violation() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "protocol violation")
}
