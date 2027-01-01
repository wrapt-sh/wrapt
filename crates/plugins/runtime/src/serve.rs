//! What the plugin answers Wrapt.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use http::{HeaderValue, Method, StatusCode};
use serde::Serialize;
use tower::ServiceExt as _;
use tracing::Instrument as _;
use wrapt_core::Ctx;
use wrapt_core::refs::Prefix;
use wrapt_core::time::Clock;
use wrapt_events::{Events, EventsError};
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{Authentication, HttpApp, ResponseResources};
use wrapt_mcp_api::{Access, ToolCall, ToolSpec};
use wrapt_plugin_link::server::refuse;
use wrapt_plugin_link::wire::{self, Describe, Health, Purged, Resume, Retried, RetryEvent};
use wrapt_plugin_link::wire::{Facts, ToolAnswer};
use wrapt_plugin_link::{CallerOf, Guard, IdempotencyKey, MAX_BODY, Mode};
use wrapt_privacy_api::wire::{Operation, PrivacyCall};
use wrapt_privacy_api::{PrivacyCtx, PrivacyError, PrivacyHandler, Redactor};

use crate::asks;
use crate::builder::{EnableStep, Host, PurgeHandler};
use crate::contracts::{self, Contracts};
use crate::data::{self, Data};
use crate::gate::{Gate, Work};
use crate::keys;
use crate::replies::{Claim, Fingerprint, Kept, Replies};
use crate::shell::{self, Shell};
use crate::websocket;

/// How long `pause` waits for writes, jobs and events that are under way.
const PAUSE_PATIENCE: Duration = Duration::from_secs(8);
/// How long the plugin may take to restore what it always has.
const ENABLE: Duration = Duration::from_secs(5);

/// Everything the routes below need.
pub(crate) struct Served {
    pub(crate) host: Host,
    pub(crate) gate: Gate,
    pub(crate) describe: Describe,
    pub(crate) tools: BTreeMap<String, ToolSpec>,
    pub(crate) privacy: Option<Arc<dyn PrivacyHandler>>,
    pub(crate) purge: Option<PurgeHandler>,
    pub(crate) shell: Shell,
    pub(crate) contracts: Contracts,
    pub(crate) data: Data,
    /// Restores what the plugin always has.
    pub(crate) enable: Option<EnableStep>,
    pub(crate) public: HttpApp,
    /// The path of the WebSocket and what answers there.
    pub(crate) websocket: Option<(&'static str, Router)>,
    pub(crate) replies: Replies,
    /// The registry with the plugin's consumers.
    pub(crate) consuming: Events,
}

pub(crate) type Plugin = State<Arc<Served>>;

/// The whole router of the plugin's socket.
pub(crate) fn router(served: Arc<Served>, guard: Guard) -> Router {
    let own = Router::new()
        .route("/describe", get(describe))
        .route("/health", get(health))
        .route("/pause", post(pause))
        .route("/resume", post(resume))
        .route("/settings", post(settings))
        .route("/recheck", post(recheck))
        .route("/tool", post(tool))
        .route("/privacy/find", post(privacy))
        .route("/privacy/export", post(privacy))
        .route("/privacy/erase", post(privacy))
        .route("/privacy/expire", post(privacy))
        .route("/purge/run", post(purge))
        .route("/consumers/retry", post(retry))
        .merge(shell::router())
        .merge(contracts::router())
        .merge(data::router());
    Router::new()
        .nest(wire::PLUGIN, own)
        .fallback(public)
        .with_state(served)
        .layer(from_fn_with_state(guard, Guard::check))
}

pub(crate) fn unavailable(mode: Mode) -> Response {
    let (code, detail) = match mode {
        Mode::Paused => (
            wire::PAUSED,
            "The plugin is being updated. Try again in a moment.",
        ),
        Mode::Maintenance | Mode::Normal => (wire::OFF, "The plugin is switched off."),
    };
    let mut response = refuse(StatusCode::SERVICE_UNAVAILABLE, code, detail);
    response
        .headers_mut()
        .insert(http::header::RETRY_AFTER, HeaderValue::from_static("5"));
    response
}

async fn describe(State(plugin): Plugin) -> Json<Describe> {
    Json(plugin.describe.clone())
}

/// Healthy means that the plugin can work with its data.
async fn health(State(plugin): Plugin) -> Response {
    let cx = Ctx::system("plugin.health", plugin.host.clock.clone());
    let reached = async {
        let mut tx = wrapt_db::Tx::begin(&plugin.host.db, plugin.host.schema.clone(), &cx).await?;
        sqlx::query("SELECT 1").execute(&mut *tx).await?;
        tx.rollback().await
    };
    match reached.await {
        Ok(()) => Json(plugin.gate.health()).into_response(),
        Err(error) => no_database(&error),
    }
}

fn no_database(error: &wrapt_db::DbError) -> Response {
    tracing::error!(%error, "the plugin cannot reach its data");
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "database_unavailable",
        "The plugin cannot reach its data.",
    )
}

async fn pause(State(plugin): Plugin) -> Json<Health> {
    Json(plugin.gate.set(Mode::Paused, PAUSE_PATIENCE).await)
}

/// Work begins: the first moment at which the plugin needs its database.
async fn resume(State(plugin): Plugin, body: Bytes) -> Result<Response, Refused> {
    let start: Resume = input(&body)?;
    let cx = Ctx::system("plugin.start", plugin.host.clock.clone());
    if let Err(error) = plugin.replies.prepare(&cx).await {
        return Ok(no_database(&error));
    }
    know(&plugin, start.facts);
    if start.mode == Mode::Normal
        && plugin.gate.mode() != Mode::Normal
        && let Some(restore) = &plugin.enable
    {
        let cx = Ctx::system("plugin.enable", plugin.host.clock.clone());
        let restored = tokio::time::timeout(ENABLE, restore(cx)).await;
        if let Err(error) = restored.unwrap_or_else(|_| Err("it took too long".to_owned())) {
            tracing::error!(error, "the plugin could not restore what it always has");
        }
    }
    Ok(Json(plugin.gate.set(start.mode, PAUSE_PATIENCE).await).into_response())
}

/// A setting changed, or a plugin came or went.
async fn settings(State(plugin): Plugin, body: Bytes) -> Result<StatusCode, Refused> {
    know(&plugin, input(&body)?);
    Ok(StatusCode::NO_CONTENT)
}

/// Somebody signed out, or their rights changed.
async fn recheck(State(plugin): Plugin, body: Bytes) -> Result<StatusCode, Refused> {
    let input: wire::Recheck = input(&body)?;
    plugin.host.core.recheck(input.user);
    plugin.host.sign_in.rights_changed(input.user);
    Ok(StatusCode::NO_CONTENT)
}

fn know(plugin: &Served, facts: Facts) {
    let values = facts.settings.into_iter().map(|v| (v.key, v.value));
    plugin.host.settings.install(values.collect());
    let named = facts.prefixes.iter().filter(|p| p.autodetect);
    let named = named
        .filter_map(|p| Prefix::try_new(&p.prefix).ok())
        .collect();
    plugin.host.graph.registry().set_foreign(named);
}

/// Runs `work` once per idempotency key; a repeat gets the first answer. The work goes on when
/// nobody waits for it any more, so its answer is there for whoever asks again.
pub(crate) async fn once(
    plugin: &Served,
    cx: Ctx,
    key: Option<String>,
    call: Fingerprint,
    work: impl Future<Output = Response> + Send + 'static,
) -> Response {
    let work = asks::working_for(cx.clone(), work);
    let Some(key) = key else {
        return work.await;
    };
    let work = keys::in_work(format!("call:{key}"), work);
    let replies = plugin.replies.clone();
    let done = async move {
        match replies.claim(&cx, &key, &call).await {
            Ok(Claim::New) => {}
            Ok(Claim::Done(kept)) => return kept.answer(),
            Ok(Claim::Running) => {
                let mut response = refuse(
                    StatusCode::CONFLICT,
                    "idempotency_in_progress",
                    "A request with this Idempotency-Key is still running; retry shortly.",
                );
                response
                    .headers_mut()
                    .insert(wire::REPEAT, HeaderValue::from_static(wire::RUNNING));
                return response;
            }
            Ok(Claim::Other) => {
                return refuse(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "idempotency_key_reused",
                    "This Idempotency-Key was already used with a different request, or before \
                     your rights changed.",
                );
            }
            Err(error) => return no_database(&error),
        }
        let (head, body) = work.await.into_parts();
        let body = to_bytes(body, MAX_BODY).await.unwrap_or_default();
        let kept = Kept::of(head.status, &head.headers, &body);
        if let Err(error) = replies.finish(&cx, &key, kept.as_ref()).await {
            tracing::error!(%error, "the answer to a call could not be kept for a repeat");
        }
        Response::from_parts(head, Body::from(body))
    };
    tokio::spawn(done.in_current_span())
        .await
        .unwrap_or_else(|error| {
            tracing::error!(%error, "a call ended early");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "An unexpected error occurred.",
            )
        })
}

/// Why a call is refused before it begins.
pub(crate) struct Refused(
    pub(crate) StatusCode,
    pub(crate) &'static str,
    pub(crate) String,
);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        refuse(self.0, self.1, &self.2)
    }
}

/// Reads the JSON body of an internal call.
pub(crate) fn input<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Refused> {
    wrapt_core::wire::from_slice(body).map_err(|e| {
        Refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "malformed_request",
            e.to_string(),
        )
    })
}

/// The context of the caller. The clock is the plugin's.
pub(crate) fn context(who: &CallerOf, clock: &Arc<dyn Clock>) -> Result<Ctx, Refused> {
    who.caller
        .ctx(clock.clone())
        .map_err(|e| Refused(StatusCode::UNAUTHORIZED, "caller_refused", e.to_string()))
}

async fn tool(
    State(plugin): Plugin,
    who: CallerOf,
    IdempotencyKey(key): IdempotencyKey,
    body: Bytes,
) -> Result<Response, Refused> {
    let cx = context(&who, &plugin.host.clock)?;
    let known = plugin.host.core.hold(&who);
    let call: wire::ToolCall = input(&body)?;
    let Some(spec) = plugin.tools.get(&call.tool) else {
        return Err(Refused(
            StatusCode::NOT_FOUND,
            "not_found",
            "There is no such tool.".to_owned(),
        ));
    };
    let work = if spec.access == Access::Read {
        Work::Read
    } else {
        Work::Write
    };
    let busy = match plugin.gate.enter(work) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    let answer = (spec.handler)(ToolCall {
        cx: cx.clone(),
        args: call.args,
    });
    let run = async move {
        let _until_done = (known, busy);
        match answer.await {
            Ok(output) => Json(ToolAnswer::Ok {
                value: output.value,
                outcome: output.outcome.as_str().to_owned(),
            })
            .into_response(),
            // The status tells `once` whether another attempt makes sense.
            Err(error) => (
                if error.retryable() || error.code.status() >= 500 {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::OK
                },
                Json(ToolAnswer::Error {
                    code: error.code.to_string(),
                    message: error.message,
                    hint: error.hint,
                }),
            )
                .into_response(),
        }
    };
    let call = Fingerprint::of(&[b"tool", &body]);
    Ok(once(&plugin, cx, key, call, run).await)
}

/// Only Wrapt itself asks for privacy work and purges.
pub(crate) fn system(who: &CallerOf, clock: &Arc<dyn Clock>) -> Result<Ctx, Refused> {
    let cx = context(who, clock)?;
    if cx.principal().is_system() {
        Ok(cx)
    } else {
        Err(Refused(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only Wrapt itself may ask for this.".to_owned(),
        ))
    }
}

async fn privacy(State(plugin): Plugin, who: CallerOf, body: Bytes) -> Result<Response, Refused> {
    let cx = system(&who, &plugin.host.clock)?;
    let _known = plugin.host.core.hold(&who);
    let call: PrivacyCall = input(&body)?;
    let _busy = match plugin.gate.enter(Work::Care) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    let Some(handler) = plugin.privacy.clone() else {
        return Err(Refused(
            StatusCode::NOT_FOUND,
            "not_found",
            "The plugin holds nothing about people.".to_owned(),
        ));
    };
    let cx = PrivacyCtx {
        ctx: cx,
        holds: call.holds,
        request: call.request,
    };
    fn answer<T: Serialize>(result: Result<T, PrivacyError>) -> Response {
        let (status, code, detail) = match result {
            Ok(report) => return Json(report).into_response(),
            Err(PrivacyError::Unavailable(why)) => {
                (StatusCode::SERVICE_UNAVAILABLE, "service_unavailable", why)
            }
            Err(PrivacyError::Invalid(why)) => {
                (StatusCode::UNPROCESSABLE_ENTITY, "validation_failed", why)
            }
            Err(PrivacyError::Forbidden) => (StatusCode::FORBIDDEN, "forbidden", String::new()),
        };
        refuse(status, code, &detail)
    }
    Ok(match call.operation {
        Operation::Find(who) => answer(handler.find(&cx, &who).await),
        Operation::Export(who) => answer(handler.export(&cx, &who).await),
        Operation::Erase(who, mode) => {
            let report = handler.erase(&cx, &who, mode).await;
            // The answers that are kept for repeats go with the person.
            if report.is_ok()
                && let Ok(redactor) = Redactor::new(&who)
                && let Err(error) = plugin
                    .replies
                    .erase(&cx.ctx, &redactor.like_patterns())
                    .await
            {
                return Ok(no_database(&error));
            }
            answer(report)
        }
        Operation::Expire(cutoffs) => answer(handler.expire(&cx, &cutoffs).await),
    })
}

async fn purge(State(plugin): Plugin, who: CallerOf) -> Result<Response, Refused> {
    let cx = system(&who, &plugin.host.clock)?;
    let _known = plugin.host.core.hold(&who);
    let _busy = match plugin.gate.enter(Work::Care) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    Ok(match &plugin.purge {
        None => Json(Purged::Done).into_response(),
        Some(handler) => match handler(cx).await {
            Ok(purged) => Json(purged).into_response(),
            Err(why) => refuse(StatusCode::SERVICE_UNAVAILABLE, "purge_failed", &why),
        },
    })
}

/// An administrator tries an event again that a consumer has set aside.
async fn retry(State(plugin): Plugin, who: CallerOf, body: Bytes) -> Result<Response, Refused> {
    let cx = context(&who, &plugin.host.clock)?;
    let _known = plugin.host.core.hold(&who);
    let input: RetryEvent = input(&body)?;
    let _busy = match plugin.gate.enter(Work::Write) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    let tried = wrapt_events::consumers::retry_parked(
        &plugin.consuming,
        &plugin.host.db,
        &cx,
        &input.consumer,
        input.id,
    );
    match tried.await {
        Ok(resolved) => Ok(Json(Retried { resolved }).into_response()),
        Err(EventsError::UnknownConsumer(_)) => Err(Refused(
            StatusCode::NOT_FOUND,
            "not_found",
            "There is no such consumer.".to_owned(),
        )),
        Err(error) => {
            tracing::error!(%error, consumer = input.consumer, "a second try did not run");
            Err(Refused(
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
                "The event could not be tried again now.".to_owned(),
            ))
        }
    }
}

/// A public route, forwarded by Wrapt after its own checks.
async fn public(
    State(plugin): Plugin,
    who: Option<CallerOf>,
    IdempotencyKey(key): IdempotencyKey,
    mut request: Request,
) -> Response {
    if let Some((path, routes)) = &plugin.websocket
        && *path == request.uri().path()
    {
        return match plugin.gate.mode() {
            Mode::Normal => websocket::open(routes, &plugin.host.sign_in, who, request).await,
            mode => unavailable(mode),
        };
    }
    let work = if matches!(*request.method(), Method::GET | Method::HEAD) {
        Work::Read
    } else {
        Work::Write
    };
    let busy = match plugin.gate.enter(work) {
        Ok(busy) => busy,
        Err(mode) => return unavailable(mode),
    };
    let known = who.as_ref().map(|who| plugin.host.core.hold(who));
    let (cx, call) = {
        let (parts, body) = request.into_parts();
        // The guard has read it before.
        let body = to_bytes(body, MAX_BODY).await.unwrap_or_default();
        let rights = who
            .as_ref()
            .and_then(|who| who.caller.credential.as_ref())
            .map_or(&b""[..], |c| c.fingerprint.as_bytes());
        let call = Fingerprint::of(&[
            parts.method.as_str().as_bytes(),
            parts.uri.to_string().as_bytes(),
            &body,
            rights,
        ]);
        request = Request::from_parts(parts, Body::from(body));
        let cx = match &who {
            Some(who) => context(who, &plugin.host.clock),
            None => Ok(Ctx::system("plugin.call", plugin.host.clock.clone())),
        };
        match cx {
            Ok(cx) => (cx, call),
            Err(refused) => return refused.into_response(),
        }
    };
    let authentication = match who {
        None => Authentication::Anonymous,
        Some(who) => {
            if let Ok(id) = HeaderValue::from_str(&who.caller.request_id.to_string()) {
                request.headers_mut().insert("x-request-id", id);
            }
            Authentication::Authenticated(Arc::new(who.caller.authenticated()))
        }
    };
    request.extensions_mut().insert(authentication);
    let answer = plugin.public.clone().oneshot(request);
    let run = async move {
        let _until_done = (known, busy);
        match answer.await {
            Ok(response) => for_repeats(response),
            Err(never) => match never {},
        }
    };
    once(&plugin, cx, key, call, run).await
}

/// Tells Wrapt what a handler said about a repeat of its request.
fn for_repeats(mut response: Response) -> Response {
    if let Some(ResponseResources(ids)) = response.extensions().get()
        && !ids.is_empty()
    {
        let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
        if let Ok(ids) = HeaderValue::from_str(&ids.join(",")) {
            response.headers_mut().insert(wire::RECORDS, ids);
        }
    }
    if response.extensions().get::<OmitStoredBody>().is_some() {
        response
            .headers_mut()
            .insert(wire::SHOWN_ONCE, HeaderValue::from_static("true"));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_that_only_a_newer_server_knows_is_left_out() {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Strict {
            mode: Mode,
        }
        let read = input::<Strict>(br#"{"mode": "paused", "added_later": 1}"#);
        assert!(matches!(read, Ok(Strict { mode: Mode::Paused })));
        assert!(input::<Strict>(b"{}").is_err());
    }
}
