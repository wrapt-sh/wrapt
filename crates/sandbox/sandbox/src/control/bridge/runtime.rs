//! One session writer serializes binding adoption with every generation-less reply.
use super::{
    BridgeContext, BridgeExit, FromGuest, RelayBridge, ShutdownRequest, Stopped, ToGuest, archive,
    binding_generation, events, operations::Requests, repo_urls,
};
use crate::GuestSession;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
    time::{Instant, timeout_at},
};
use wrapt_threads_api::internal::{DriverCommand, ReportError, ReportErrorClass, step_keys};

// No Debug: responses can contain credentials, event bodies and archived sessions.
pub(super) enum Output {
    Message(Value),
    Hello,
    Credentials {
        generation: u64,
        message: Value,
    },
    Skill {
        generation: u64,
        message: Value,
    },
    Binding {
        binding: Value,
        force: bool,
    },
    Commands {
        generation: u64,
        commands: Vec<DriverCommand>,
    },
    Shutdown {
        request: ShutdownRequest,
        adopted: oneshot::Sender<()>,
    },
}
type CommandGenerations = Arc<Mutex<HashMap<u64, u64>>>;

#[derive(Default)]
pub struct CoreRelayBridge;
#[async_trait::async_trait]
impl RelayBridge for CoreRelayBridge {
    async fn run(&self, mut ctx: BridgeContext, session: GuestSession) -> BridgeExit {
        let GuestSession { tx, mut rx } = session;
        let (output, outgoing) = mpsc::channel(128);
        let (generation, current) = watch::channel(ctx.generation);
        let commands = CommandGenerations::default();
        let mut tasks = JoinSet::new();
        let (writer_done, mut finished) = oneshot::channel();
        let bindings = ctx.control.bindings.clone();
        let initial_binding = ctx.control.initial_binding.clone();
        let template = ctx.repo_url_template.clone();
        let command_generations = commands.clone();
        tasks.spawn(async move {
            writer(
                tx,
                outgoing,
                bindings,
                generation,
                initial_binding,
                template,
                command_generations,
            )
            .await;
            let _ = writer_done.send(());
        });
        let requests = Requests {
            core: ctx.core.clone(),
            sandbox: ctx.sandbox.clone(),
            output,
        };
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        tasks.spawn(events::run(requests.clone(), event_rx));
        let (step_tx, mut step_rx) = mpsc::unbounded_channel();
        let steps = requests.clone();
        tasks.spawn(async move {
            // The core's step rows are last-write-wins. A slow `running` POST
            // must finish before its corresponding `done` or `failed` POST.
            while let Some(report) = step_rx.recv().await {
                steps.steps(report).await;
            }
        });
        let command_poll = tasks.spawn(requests.clone().poll_commands(current.clone()));
        let binding_refresh = tasks.spawn(requests.clone().refresh_periodically());
        let mut archives = HashMap::new();
        let mut shutdown_sent = false;
        let mut shutdown_deadline = None;
        loop {
            tokio::select! {
                _=&mut finished=>return BridgeExit::Closed,
                _=tasks.join_next()=>{},
                request=ctx.control.shutdown_requested(),if !shutdown_sent=>{
                    let Some(request)=request else{return BridgeExit::Closed;};
                    shutdown_deadline=Some(Instant::now()+Duration::from_millis(request.deadline_ms));
                    // The writer adopts the control-plane generation without inventing
                    // a binding. Do not ingest final guest messages until it has done so.
                    let (adopted,ready)=oneshot::channel();
                    requests.push(Output::Shutdown {request,adopted}).await;
                    if ready.await.is_err(){return BridgeExit::Closed;}
                    shutdown_sent=true;
                }
                line=rx.recv()=>{
                    let Some(line)=line else{return BridgeExit::Closed;};
                    let Ok(value)=serde_json::from_str::<Value>(&line) else {continue;};
                    let message_type=value.get("t").and_then(Value::as_str).unwrap_or_default().to_owned();
                    let Ok(message)=serde_json::from_value::<FromGuest>(value) else {continue;};
                    let generation=*current.borrow();
                    let call=requests.clone();
                    match message {
                        FromGuest::Hello {..}=>{tasks.spawn(async move {call.push(Output::Hello).await;});}
                        FromGuest::Events {events}=>{
                            let at=Instant::now();
                            for event in events {let _=event_tx.send(events::Queued {generation,at,event});}
                        }
                        FromGuest::Ack {seq,outcome,detail}=>{
                            let generation=commands.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&seq).copied().unwrap_or(generation);
                            tasks.spawn(async move {call.ack(seq,generation,outcome,detail).await;});
                        }
                        FromGuest::NeedSeat {fence}=>{tasks.spawn(async move {call.seat(generation,fence).await;});}
                        FromGuest::NeedCredentials {generation, request}=>{tasks.spawn(async move {call.credentials(generation, request).await;});}
                        FromGuest::NeedSkill {generation,name,version,plugin,plugin_version}=>{tasks.spawn(async move {call.skill(generation,name,version,plugin,plugin_version).await;});}
                        FromGuest::WriteBack {id,credential_id,fence,content,login_revision,..}=>{
                            // The generation fences this control plane; the immutable
                            // fence and credential still authorize the departing lease.
                            tasks.spawn(async move {call.write_back(id,credential_id,generation,fence,content,login_revision).await;});
                        }
                        FromGuest::Limit(report)=>{tasks.spawn(async move {call.limits(report).await;});}
                        FromGuest::Steps(report)=>{
                            if report.steps.iter().any(|s|s.key==step_keys::FETCH_REPOS && s.state==wrapt_threads_api::StepState::Failed) {
                                ctx.control.report_fatal(report.generation,ReportError {class:ReportErrorClass::RepoAccess,retryable:false,detail:"Repository checkout failed".into()});
                            }
                            let _=step_tx.send(report);
                        }
                        FromGuest::RepoConfig(report)=>{tasks.spawn(async move {call.repo_config(report).await;});}
                        FromGuest::DriverFailed {detail}=>ctx.control.report_fatal(generation,ReportError {class:ReportErrorClass::DriverFailed,retryable:false,detail:detail.chars().take(500).collect()}),
                        FromGuest::Archive(part)=>{
                            let sender=archives.entry(part.archive_id).or_insert_with(||{
                                let (sender,parts)=mpsc::unbounded_channel();
                                tasks.spawn(archive::upload(call,parts));
                                sender
                            });
                            let _=sender.send(part.with_generation(generation));
                        }
                        FromGuest::NeedRestore {agent,session_id}=>{tasks.spawn(archive::restore(call,agent,session_id));}
                        FromGuest::Pong=>{},
                        FromGuest::Other=>tracing::debug!(message_type=%message_type.chars().take(100).collect::<String>(),"unknown guest relay message"),
                        FromGuest::Stopped {dirty,write_back_confirmed}=>{
                            let stopped=Stopped {dirty,write_back_confirmed};
                            // Stop background producers and close every ingestion queue.
                            // Their consumers drain queued work, including retries, while
                            // the writer stays alive to send all final acknowledgements.
                            command_poll.abort();
                            binding_refresh.abort();
                            drop(event_tx);
                            drop(step_tx);
                            drop(archives);
                            drop(call);
                            drop(requests);
                            let drain=async {while tasks.join_next().await.is_some() {}};
                            if let Some(deadline)=shutdown_deadline {
                                let _=timeout_at(deadline,drain).await;
                            } else {
                                drain.await;
                            }
                            ctx.control.report_stopped(stopped);
                            return BridgeExit::Stopped(stopped);
                        }
                    }
                }
            }
        }
        // A closed relay or an expired drain deadline cancels any remaining tasks.
    }
}

async fn write(tx: &mpsc::Sender<String>, message: &impl Serialize) -> Result<(), ()> {
    let line = serde_json::to_string(message).map_err(|_| ())?;
    tx.send(line).await.map_err(|_| ())
}

async fn writer(
    tx: mpsc::Sender<String>,
    mut output: mpsc::Receiver<Output>,
    mut bindings: watch::Receiver<Option<Value>>,
    generation: watch::Sender<u64>,
    mut last_binding: Option<Value>,
    template: String,
    commands: CommandGenerations,
) {
    loop {
        // Worker binding updates take priority over replies already queued by HTTP tasks.
        let message = tokio::select! {biased;
            changed=bindings.changed()=>{
                if changed.is_err(){return;}
                let binding=bindings.borrow_and_update().clone();
                let Some(binding)=binding else {continue;};
                Output::Binding {binding,force:true}
            }
            message=output.recv()=>{
                let Some(message)=message else {return;};
                message
            }
        };
        let result = match message {
            Output::Message(value) => write(&tx, &value).await,
            Output::Hello => {
                let current = *generation.borrow();
                write(
                    &tx,
                    &ToGuest::HelloAck {
                        generation: current,
                    },
                )
                .await
            }
            Output::Credentials {
                generation: requested,
                message,
            } => {
                // `credentials` has no wire generation. Only this writer may decide
                // whether the response still belongs to the last binding sent.
                if requested != *generation.borrow() {
                    continue;
                }
                write(&tx, &message).await
            }
            Output::Skill {
                generation: requested,
                message,
            } => {
                // Like credentials: an answer for an old generation is never delivered.
                if requested != *generation.borrow() {
                    continue;
                }
                write(&tx, &message).await
            }
            Output::Binding { binding, force } => {
                let Ok(next) = binding_generation(&binding) else {
                    continue;
                };
                if next < *generation.borrow()
                    || (!force && last_binding.as_ref() == Some(&binding))
                {
                    continue;
                }
                let urls = repo_urls(&binding, &template);
                if write(
                    &tx,
                    &ToGuest::Binding {
                        binding: &binding,
                        repo_urls: urls,
                    },
                )
                .await
                .is_err()
                {
                    return;
                }
                if next != *generation.borrow() {
                    generation.send_replace(next);
                }
                last_binding = Some(binding);
                Ok(())
            }
            Output::Commands {
                generation: requested,
                commands: batch,
            } => {
                if requested != *generation.borrow() {
                    continue;
                }
                {
                    let mut delivered = commands
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for command in &batch {
                        delivered.insert(command.seq, command.generation);
                    }
                }
                write(&tx, &json!({"t":"commands","commands":batch})).await
            }
            Output::Shutdown { request, adopted } => {
                if request.generation > *generation.borrow() {
                    generation.send_replace(request.generation);
                }
                let _ = adopted.send(());
                write(
                    &tx,
                    &ToGuest::Shutdown {
                        deadline_ms: request.deadline_ms,
                    },
                )
                .await
            }
        };
        if result.is_err() {
            return;
        }
    }
}
