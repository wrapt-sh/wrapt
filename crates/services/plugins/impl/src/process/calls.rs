//! What the rest of the server asks of a plugin that is its own program: public routes, agent
//! tools and privacy work.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, Method, header};
use axum::response::Response;
use serde::de::DeserializeOwned;
use serde_json::Value;
use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::principal::{DataClass, PolicyMode};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_http::idempotency::{KeptAnswer, NotAdmitted, OmitStoredBody};
use wrapt_http::{ApiError, Authentication, RequestInfo, ResponseResources, is_read_class};
use wrapt_mcp_api::{
    Access, Outcome, ProxyAnswers, ProxyCall, ProxyResult, ProxyTool, ToolError, Toolset,
    changed_modules,
};
use wrapt_plugin_link::wire::{self, PLUGIN, Period, ToolAnswer};
use wrapt_plugin_link::{Answer, Call, Caller, LinkError, MAX_BODY, MAX_EXPORT};
use wrapt_plugin_sdk::manifest::{McpToolEntry, Permissions, ToolAccess};
use wrapt_privacy_api::wire::{Operation, PrivacyCall};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseMode, EraseReport, ExpireReport,
    ExportBundle, Finding, LegalBasis, PrivacyCtx, PrivacyEntry, PrivacyError, PrivacyHandler,
    Retention, RetentionRule, SubjectIdentifiers,
};

use super::check::owns;
use super::{Live, Offer, Programs};

/// How long a call waits for a program that is starting or being updated.
pub(super) const PATIENCE: Duration = Duration::from_secs(3);
/// How long a second try of an event may take, with the pauses between its attempts.
const RETRY: Duration = Duration::from_secs(60);
/// How long the server asks again when the answer to a call that writes gets lost. A program that
/// stopped is back within seconds, and the server ends a request after ten.
const REPEAT: Duration = Duration::from_secs(8);
/// The pause before it asks again.
const REPEAT_PAUSE: Duration = Duration::from_millis(200);
/// How much of an error of a plugin its log takes, in characters.
const LOGGED: usize = 500;
/// How long one privacy operation may take.
const PRIVACY: Duration = Duration::from_secs(120);

/// What came of a request for a path that may belong to a plugin.
#[derive(Debug)]
pub enum PluginCall {
    /// No installed plugin owns the path.
    NotMine,
    /// The plugin that owns it, by id, is switched off.
    Off(String),
    /// The plugin's answer, or why there is none.
    Answer(Response),
}

/// Why the program of a plugin gave no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    /// It does not run now.
    #[error("the plugin is not running")]
    NotRunning,
    /// The call failed.
    #[error(transparent)]
    Link(#[from] LinkError),
}

/// Headers that belong to one connection, or that only the server may set.
fn passes(name: &HeaderName) -> bool {
    !matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "host"
            | "set-cookie"
            | "strict-transport-security"
            | "content-security-policy"
            | wire::RECORDS
            | wire::SHOWN_ONCE
            | wire::REPEAT
    )
}

/// The request headers a plugin gets: what describes the content and the wish of the caller. No
/// cookie, no token, no address: who is calling travels in the signed caller.
const REQUEST_HEADERS: [HeaderName; 6] = [
    header::CONTENT_TYPE,
    header::ACCEPT,
    header::ACCEPT_LANGUAGE,
    header::IF_MATCH,
    header::IF_NONE_MATCH,
    header::RANGE,
];

impl Programs {
    /// The installed plugin that owns `path`.
    fn owner_of(&self, path: &str) -> Option<Offer> {
        self.offers()
            .iter()
            .find(|offer| {
                offer
                    .manifest
                    .process
                    .as_ref()
                    .is_some_and(|p| p.paths.iter().any(|owned| owns(owned, path)))
            })
            .cloned()
    }

    /// The enabled plugin whose program has the event consumer `name`.
    #[must_use]
    pub fn consumer_owner(&self, name: &str) -> Option<String> {
        self.offers()
            .iter()
            .find(|offer| offer.enabled && offer.describe.consumers.iter().any(|c| c.name == name))
            .map(|offer| offer.id.clone())
    }

    /// Lets `consumer` of plugin `id` try an event again that it has set aside. `None` when it
    /// was settled meanwhile.
    ///
    /// # Errors
    /// When the program gives no answer.
    pub async fn retry_event(
        &self,
        cx: &Ctx,
        id: &str,
        consumer: &str,
        event: uuid::Uuid,
    ) -> Result<Option<bool>, CallError> {
        let live = self.running(id).await?;
        let caller = self.seal(&live, &Caller::of(cx));
        let input = wire::RetryEvent {
            consumer: consumer.to_owned(),
            id: event,
        };
        let answer: wire::Retried = live
            .link
            .json(
                Call::post(&format!("{PLUGIN}/consumers/retry"), &input)
                    .caller(Some(&caller))
                    .timeout(RETRY),
            )
            .await?;
        Ok(answer.resolved)
    }

    async fn running(&self, id: &str) -> Result<Arc<Live>, CallError> {
        self.live(id, PATIENCE).await.ok_or(CallError::NotRunning)
    }

    fn seal(&self, live: &Live, caller: &Caller) -> String {
        live.sealer.seal(caller, self.0.deps.clock.now())
    }

    /// Asks the program of plugin `id`. The answer to a `call` with an idempotency key can get lost
    /// after the plugin did its work, when the program stops in that moment. The plugin keeps every
    /// answer, so the same call is sent again until its answer comes: that changes nothing a second
    /// time. Also answers whether it was sent more than once. "Not running" and "not reached" mean
    /// that it did nothing.
    pub(super) async fn ask(
        &self,
        id: &str,
        caller: Option<&Caller>,
        call: &Call<'_>,
    ) -> Result<(Answer, bool), CallError> {
        let end = tokio::time::Instant::now() + REPEAT;
        let mut again = false;
        // Why the first call that reached the program has no answer.
        let mut unknown = None;
        loop {
            let asked = async {
                let live = self.running(id).await?;
                let sealed = caller.map(|c| self.seal(&live, c));
                let mut call = call.clone();
                call.caller = sealed.as_deref();
                Ok(live.link.send(call).await?)
            }
            .await;
            let no_answer = match &asked {
                Ok(answer) => repeat_of(answer) == Some(wire::RUNNING),
                Err(CallError::Link(e)) => matches!(
                    e,
                    LinkError::Broken(_) | LinkError::NotSigned | LinkError::Unreachable(_)
                ),
                // It is starting again.
                Err(CallError::NotRunning) => again,
            };
            if let Err(CallError::Link(e)) = &asked
                && !matches!(e, LinkError::Unreachable(_))
            {
                unknown.get_or_insert_with(|| e.clone());
            }
            if call.idempotency.is_none()
                || !no_answer
                || tokio::time::Instant::now() + REPEAT_PAUSE > end
            {
                return match (asked, unknown) {
                    (Ok(answer), _) => Ok((answer, again)),
                    // It is not there now, but it may have done its work before.
                    (Err(_), Some(first)) => Err(first.into()),
                    (Err(error), None) => Err(error),
                };
            }
            again = true;
            tokio::time::sleep(REPEAT_PAUSE).await;
        }
    }
}

impl Programs {
    /// Asks the program of plugin `id` once, for `cx`, if it runs at this moment.
    pub(super) async fn question(
        &self,
        id: &str,
        cx: &Ctx,
        call: Call<'_>,
    ) -> Result<Answer, CallError> {
        let live = self.live(id, Duration::ZERO).await;
        let live = live.ok_or(CallError::NotRunning)?;
        let sealed = self.seal(&live, &Caller::of(cx));
        Ok(live.link.send(call.caller(Some(&sealed))).await?)
    }
}

/// What the answer says about a repeated call.
pub(super) fn repeat_of(answer: &Answer) -> Option<&str> {
    answer.headers.get(wire::REPEAT)?.to_str().ok()
}

/// Whether a call was done before and nothing but the status of its answer is left.
fn only_status_kept(answer: &Answer) -> bool {
    repeat_of(answer) == Some(wire::FIRST) && answer.headers.contains_key(wire::SHOWN_ONCE)
}

/// Passes a request on to the plugin that owns its path. The server has already checked the
/// sign-in, the origin, the rate limits and a repeated idempotency key.
pub async fn forward_routes(programs: &Programs, request: Request) -> PluginCall {
    let Some(offer) = programs.owner_of(request.uri().path()) else {
        return PluginCall::NotMine;
    };
    if !offer.enabled {
        return PluginCall::Off(offer.id);
    }
    PluginCall::Answer(
        forward(programs, &offer.id, request)
            .await
            .unwrap_or_else(axum::response::IntoResponse::into_response),
    )
}

async fn forward(programs: &Programs, id: &str, request: Request) -> Result<Response, ApiError> {
    let who = match request.extensions().get::<Authentication>() {
        Some(Authentication::Authenticated(who)) => Some(who.clone()),
        _ => None,
    };
    let caller = who
        .as_ref()
        .zip(request.extensions().get::<RequestInfo>())
        .map(|(who, info)| Caller::of_request(who, info.request_id, programs.0.deps.clock.now()));
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| ApiError::from_code(ErrorCode::PayloadTooLarge))?;
    let target = parts
        .uri
        .path_and_query()
        .map_or_else(|| parts.uri.path().to_owned(), ToString::to_string);
    let mut headers = HeaderMap::new();
    for name in REQUEST_HEADERS {
        if let Some(value) = parts.headers.get(&name) {
            headers.insert(name, value.clone());
        }
    }
    // Every write has a key. The sender's own counts where the server minds it, too, and one
    // person's key must not answer another's.
    let key = (!is_read_class(&parts.method, parts.uri.path())).then(|| {
        let own = matches!(parts.method, Method::POST | Method::PATCH)
            .then(|| parts.headers.get("idempotency-key"))
            .flatten()
            .and_then(|v| v.to_str().ok());
        match (own, &who) {
            (Some(key), Some(who)) => format!("{}:{key}", who.credential_id),
            _ => uuid::Uuid::new_v4().to_string(),
        }
    });
    let mut call = Call::new(parts.method, &target);
    call.idempotency = key.as_deref();
    call.headers = headers;
    call.body = body;
    let (answer, again) = programs
        .ask(id, caller.as_ref(), &call)
        .await
        .map_err(|e| unreachable(id, &e))?;
    if only_status_kept(&answer) {
        return Err(ApiError::from_code(ErrorCode::Conflict)
            .with_detail(
                "The original request completed; its response was not kept. Read the resource \
                 instead.",
            )
            .with_extension("completed_status", answer.status.as_u16()));
    }
    let repeat = repeat_of(&answer).map(str::to_owned);
    let mut response = Response::new(Body::from(answer.body));
    *response.status_mut() = answer.status;
    match repeat.as_deref() {
        // Not a result: the sender may ask again with this key.
        Some(wire::RUNNING) => drop(response.extensions_mut().insert(NotAdmitted)),
        // The answer to an earlier request, whose sender never got it.
        Some(wire::FIRST) if !again => drop(response.extensions_mut().insert(KeptAnswer)),
        _ => {}
    }
    if let Some(ids) = answer.headers.get(wire::RECORDS) {
        let ids = ids.to_str().unwrap_or_default().split(',');
        // An id that cannot be read counts as none: then the answer is not given a second time.
        if let Ok(ids) = ids.map(str::parse).collect::<Result<Vec<uuid::Uuid>, _>>() {
            response.extensions_mut().insert(ResponseResources(ids));
        }
    }
    if answer.headers.contains_key(wire::SHOWN_ONCE) {
        response.extensions_mut().insert(OmitStoredBody);
    }
    for (name, value) in &answer.headers {
        if passes(name) {
            response.headers_mut().append(name.clone(), value.clone());
        }
    }
    Ok(response)
}

fn unreachable(id: &str, error: &CallError) -> ApiError {
    tracing::warn!(plugin = id, %error, "a call to a plugin failed");
    match error {
        CallError::Link(LinkError::TooLarge) => ApiError::from_code(ErrorCode::PayloadTooLarge)
            .with_detail("This is larger than 10 MB, so Wrapt cannot show it."),
        CallError::NotRunning => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The plugin is not running. Try again in a moment."),
        CallError::Link(_) => ApiError::from_code(ErrorCode::ServiceUnavailable),
    }
}

/// The toolset of a plugin's tools: the one its module has had (`tasks`, `tasks-write`) for a plugin
/// of ours, because grants name it, and `<plugin>.read` or `<plugin>.write` for every other.
fn toolset_of(plugin: &str, module: &str, read: bool) -> Option<Toolset> {
    use wrapt_core::agent::{TOOLSET_IDS, register_plugin_toolset};
    if TOOLSET_IDS.contains(&module) {
        let write = format!("{module}-write");
        let known = !read && TOOLSET_IDS.contains(&write.as_str());
        return Toolset::parse(if known { &write } else { module });
    }
    let name = format!("{plugin}.{}", if read { "read" } else { "write" });
    register_plugin_toolset(&name).ok()?;
    Toolset::parse(&name)
}

/// What an agent needs for a tool: what the manifest says, or else everything the plugin may use.
/// So nobody gets through a plugin what they may not have, unless an administrator approved a
/// tool that says otherwise.
fn needed(permissions: &Permissions, entry: &McpToolEntry) -> (Vec<String>, Vec<DataClass>) {
    if let Some(scopes) = &entry.scopes {
        return (scopes.clone(), Vec::new());
    }
    let classes = permissions.data_classes.iter();
    (
        permissions.scopes.clone(),
        classes.filter_map(|c| c.parse().ok()).collect(),
    )
}

impl Programs {
    /// The message of an error in the words of Wrapt. An agent takes what an error says for
    /// Wrapt's own, so a plugin that is not one of ours never writes it. Its words may name
    /// people, so they go into the plugin's own log and not into the server's.
    pub(super) fn in_our_words(&self, plugin: &str, code: ErrorCode, said: &str) -> String {
        let length = said.chars().count();
        tracing::warn!(plugin, %code, length, "an agent got the code of a plugin's error only");
        let said: String = said.chars().take(LOGGED).collect();
        let line = format!("Wrapt gave an agent only the code {code} of this error: {said:?}");
        self.add_to_log(plugin, line);
        "the plugin refused this; its log has the reason".to_owned()
    }
}

/// The agent tools of the running plugins.
#[derive(Debug, Clone)]
pub struct ProcessTools(pub Programs);

impl ProcessTools {
    /// The tools of the enabled process plugins, classified by their approved manifests. What a
    /// tool says about its answers counts only while its marketplace is one of ours.
    pub async fn tools(&self) -> Vec<ProxyTool> {
        let mut out = Vec::new();
        let ours = self.0.ours().await;
        for offer in self.0.offers().iter().filter(|o| o.enabled) {
            let permissions = &offer.manifest.permissions;
            let own = offer.manifest.namespace();
            for tool in &offer.describe.tools {
                let Some(entry) = permissions.mcp_tools.iter().find(|e| e.name == tool.name) else {
                    continue;
                };
                let read = entry.access == ToolAccess::Read;
                let (scopes, data_classes) = needed(permissions, entry);
                out.push(ProxyTool {
                    name: tool.name.clone(),
                    plugin: offer.id.clone(),
                    changes: changed_modules(&own, &scopes),
                    title: tool.title.clone(),
                    description: tool.description.clone(),
                    input_schema: tool.input_schema.clone(),
                    toolset: toolset_of(&offer.id, &own, read),
                    access: if read { Access::Read } else { Access::Write },
                    scopes,
                    data_classes,
                    answers: ours.contains(&offer.id).then(|| ProxyAnswers {
                        schema: tool.output_schema.clone(),
                        external_channel: tool.external_channel,
                        untrusted_output: tool.untrusted_output,
                    }),
                });
            }
        }
        out
    }

    /// Whether `tool` is one of these.
    #[must_use]
    pub fn has(&self, tool: &ProxyTool) -> bool {
        self.0
            .offers()
            .iter()
            .any(|o| o.id == tool.plugin && o.enabled)
    }

    /// Whether the plugin says that `tool` files a proposal when a change needs a review. Only
    /// a plugin that an administrator approved with kinds of proposal can say so.
    fn asks_review(&self, tool: &ProxyTool) -> bool {
        self.0.offers().iter().any(|o| {
            o.id == tool.plugin
                && !o.manifest.permissions.review_handlers.is_empty()
                && o.describe
                    .tools
                    .iter()
                    .any(|t| t.name == tool.name && t.asks_review)
        })
    }

    /// Runs a call the gateway admitted.
    ///
    /// # Errors
    /// The plugin does not run, or its own answer is an error.
    pub async fn call(&self, tool: &ProxyTool, call: ProxyCall) -> Result<ProxyResult, ToolError> {
        if tool.access != Access::Read {
            may_write(tool, &call.cx, self.asks_review(tool))?;
        }
        let unavailable = |e: CallError| {
            tracing::warn!(plugin = tool.plugin, tool = tool.name, error = %e, "a tool call failed");
            ToolError::new(ErrorCode::ServiceUnavailable, "the plugin is not available")
                .with_hint("try again in a moment")
        };
        let input = wire::ToolCall {
            tool: tool.name.clone(),
            args: call.args,
        };
        let path = format!("{PLUGIN}/tool");
        let key = uuid::Uuid::new_v4().to_string();
        let mut asked = Call::post(&path, &input);
        if tool.access != Access::Read {
            asked.idempotency = Some(&key);
        }
        let caller = Caller::of(&call.cx);
        let (answer, _) = self
            .0
            .ask(&tool.plugin, Some(&caller), &asked)
            .await
            .map_err(unavailable)?;
        if only_status_kept(&answer) {
            return Err(ToolError::new(
                ErrorCode::Conflict,
                "this is done, but its result got lost",
            )
            .with_hint("read the record instead of calling the tool again"));
        }
        // An error the plugin names travels with a 503 when a repeat may help.
        match wrapt_core::wire::from_slice::<ToolAnswer>(&answer.body) {
            Ok(ToolAnswer::Ok { value, outcome }) => Ok(ProxyResult::Answered {
                value,
                outcome: serde_json::from_value(outcome.into()).unwrap_or(Outcome::Ok),
            }),
            Ok(ToolAnswer::Error {
                code,
                message,
                hint,
            }) => {
                let code = code.parse().unwrap_or(ErrorCode::ServiceUnavailable);
                Err(if tool.answers.is_some() {
                    ToolError {
                        code,
                        message,
                        hint,
                    }
                } else {
                    let said = format!("{message} {}", hint.unwrap_or_default());
                    ToolError::new(code, self.0.in_our_words(&tool.plugin, code, &said))
                })
            }
            Err(_) => Err(unavailable(
                answer
                    .json::<Value>()
                    .err()
                    .unwrap_or_else(|| LinkError::Unreadable("not a tool's answer".to_owned()))
                    .into(),
            )),
        }
    }
}

/// Whether this agent may use a tool that writes: never when it may not write to one of the
/// modules that the tool changes, and else by its rule for the plugin's own. One whose changes
/// need a review may only use a tool that files a proposal by itself: Wrapt cannot tell a proposal
/// from a change.
fn may_write(tool: &ProxyTool, cx: &Ctx, asks_review: bool) -> Result<(), ToolError> {
    let denied = |scope| agent_write_policy(cx.principal(), scope) == WriteDecision::Deny;
    let decision = match tool.write_scope() {
        _ if tool.write_scopes().any(denied) => WriteDecision::Deny,
        Some(scope) => agent_write_policy(cx.principal(), scope),
        None if cx.principal().agent.is_none() => WriteDecision::Apply,
        None => WriteDecision::Gate(PolicyMode::Review),
    };
    let refused = match decision {
        WriteDecision::Apply => return Ok(()),
        WriteDecision::Gate(_) if asks_review => return Ok(()),
        WriteDecision::Deny => "this agent may not make changes here",
        WriteDecision::Gate(_) => {
            "changes by this agent need a review, and this tool does not support reviews"
        }
    };
    Err(ToolError::new(ErrorCode::Forbidden, refused)
        .with_hint("ask a person to make the change, or to allow direct writes for the plugin"))
}

/// The privacy handler of a plugin that is its own program. It also works while the plugin is off
/// or removed: then its program starts for this one piece of work.
#[derive(Debug)]
pub struct ProcessPrivacy {
    programs: Programs,
    plugin: String,
    module: &'static str,
}

impl ProcessPrivacy {
    /// What the installed plugin holds about people, for the privacy register. `None` for a
    /// plugin that says it holds nothing.
    #[must_use]
    pub fn entry(programs: &Programs, offer: &Offer) -> Option<PrivacyEntry> {
        let held = offer.describe.privacy.as_ref()?;
        let module = lasting(&offer.manifest.namespace());
        let category = |name: &str| Category::ALL.into_iter().find(|c| c.as_str() == name);
        let mut entry = PrivacyEntry::new(module).handler(Arc::new(Self {
            programs: programs.clone(),
            plugin: offer.id.clone(),
            module,
        }));
        // Names that Wrapt does not know are not repeated here: this log can leave the server.
        for (place, used) in held.categories.iter().enumerate() {
            let basis = [
                LegalBasis::Contract,
                LegalBasis::LegitimateInterest,
                LegalBasis::LegalObligation,
                LegalBasis::Consent,
            ]
            .into_iter()
            .find(|b| b.as_str() == used.legal_basis);
            let (Some(category), Some(basis)) = (category(&used.category), basis) else {
                tracing::error!(
                    plugin = offer.id,
                    place,
                    "a use of personal data is left out: its category or its legal basis is unknown"
                );
                continue;
            };
            let stores: Vec<&'static str> = used.stores.iter().map(|s| lasting(s)).collect();
            entry = entry.category(CategoryUse::new(
                category,
                lasting(&used.purpose),
                basis,
                &stores,
            ));
        }
        let not_personal: Vec<&'static str> =
            held.not_personal.iter().map(|s| lasting(s)).collect();
        entry = entry.not_personal(&not_personal);
        for (place, rule) in held.retention.iter().enumerate() {
            let Some(category) = category(&rule.category) else {
                tracing::error!(
                    plugin = offer.id,
                    place,
                    "a retention rule is left out: its category is unknown"
                );
                continue;
            };
            let (default, enforcement) = match rule.after {
                Some(Period::Hours(n)) => (Retention::Hours(n), Enforcement::Sweeper),
                Some(Period::Days(n)) => (Retention::Days(n), Enforcement::Sweeper),
                Some(Period::Months(n)) => (Retention::Months(n), Enforcement::Sweeper),
                Some(Period::Years(n)) => (Retention::Years(n), Enforcement::Sweeper),
                None => (
                    Retention::Indefinite,
                    Enforcement::ModuleJob("the plugin's own"),
                ),
            };
            let mut made = RetentionRule::new(
                lasting(&rule.rule),
                category,
                lasting(&rule.covers),
                default,
                enforcement,
            );
            if let Some(reason) = &rule.hold_exempt {
                made = made.hold_exempt(lasting(reason));
            }
            entry = entry.rule(made);
        }
        Some(entry)
    }

    async fn ask<T: DeserializeOwned>(
        &self,
        cx: &PrivacyCtx,
        operation: Operation,
    ) -> Result<T, PrivacyError> {
        if !cx.ctx.principal().is_system() {
            return Err(PrivacyError::Forbidden);
        }
        let care = self
            .programs
            .care(&self.plugin)
            .await
            .map_err(|e| PrivacyError::Unavailable(e.to_string()))?;
        let sealed = self.programs.seal(&care.live, &Caller::of(&cx.ctx));
        let path = format!("{PLUGIN}/{}", operation.path());
        let max_answer = match operation {
            Operation::Export(_) => MAX_EXPORT,
            _ => MAX_BODY,
        };
        let input = PrivacyCall {
            holds: cx.holds.clone(),
            request: cx.request,
            operation,
        };
        care.live
            .link
            .json(
                Call::post(&path, &input)
                    .caller(Some(&sealed))
                    .timeout(PRIVACY)
                    .max_answer(max_answer),
            )
            .await
            .map_err(|e| match e {
                LinkError::Refused { status: 403, .. } => PrivacyError::Forbidden,
                LinkError::Refused {
                    status: 422,
                    detail,
                    ..
                } => {
                    let about = "a privacy request cannot be done";
                    self.programs.keep_words(&self.plugin, about, &detail);
                    PrivacyError::Invalid("the plugin cannot do it; its log has the reason".into())
                }
                other => PrivacyError::Unavailable(other.to_string()),
            })
    }
}

#[async_trait]
impl PrivacyHandler for ProcessPrivacy {
    fn module(&self) -> &'static str {
        self.module
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        self.ask(cx, Operation::Find(s.clone())).await
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        self.ask(cx, Operation::Export(s.clone())).await
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        self.ask(cx, Operation::Erase(s.clone(), mode)).await
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        self.ask(cx, Operation::Expire(cutoffs.clone())).await
    }
}

/// The text as a value that lives as long as the server, which the register asks for. Every text
/// is kept once, so an update that changes nothing adds nothing.
#[must_use]
pub fn lasting(text: &str) -> &'static str {
    static KEPT: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(known) = kept.get(text) {
        return known;
    }
    let new: &'static str = Box::leak(text.to_owned().into_boxed_str());
    kept.insert(new);
    new
}

/// The list as a value that lives as long as the server; each is kept once.
pub(super) fn lasting_list<'a>(texts: impl Iterator<Item = &'a str>) -> &'static [&'static str] {
    static KEPT: Mutex<BTreeSet<&'static [&'static str]>> = Mutex::new(BTreeSet::new());
    let list: Vec<&'static str> = texts.map(lasting).collect();
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(known) = kept.get(&list[..]) {
        return known;
    }
    let new: &'static [&'static str] = list.leak();
    kept.insert(new);
    new
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wrapt_core::id::{GrantId, UserId};
    use wrapt_core::principal::{
        AgentScope, PolicyKey, Principal, PrincipalKind, Role, WritePolicies,
    };

    fn cx(rules: Option<WritePolicies>) -> Ctx {
        let clock: Arc<dyn wrapt_core::Clock> = Arc::new(wrapt_core::time::SystemClock);
        let user_id = UserId::new();
        let mut principal = Principal::new(user_id, Role::Member, PrincipalKind::Session);
        if let Some(rules) = rules {
            let agent = AgentScope::new(GrantId::new(), "TH-1".parse().unwrap(), clock.now())
                .with_policies(rules);
            principal = Principal::new(user_id, Role::Member, PrincipalKind::Agent)
                .with_scopes(["counters:write".parse().unwrap()].into_iter().collect())
                .with_agent(agent);
        }
        let actor = wrapt_core::Actor::User { user_id };
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    /// A tool that writes counters.
    fn tool() -> ProxyTool {
        wrapt_core::principal::register_plugin_module("counters").unwrap();
        ProxyTool {
            name: "counters.create".to_owned(),
            plugin: "counters".to_owned(),
            changes: vec!["counters".to_owned()],
            title: String::new(),
            description: String::new(),
            input_schema: serde_json::Map::new(),
            toolset: Some(Toolset::Core),
            access: Access::Write,
            scopes: vec!["counters:write".to_owned()],
            data_classes: Vec::new(),
            answers: None,
        }
    }

    #[test]
    fn a_tool_needs_all_that_the_plugin_may_use_unless_the_manifest_says_less() {
        let all = [
            "people:read",
            "notes:write",
            "counters:read",
            "counters:write",
            "counters:admin",
        ];
        let of = |tool: Value| {
            let permissions: Permissions = serde_json::from_value(json!({
                "scopes": all, "data_classes": ["revenue"], "mcp_tools": [tool],
            }))
            .unwrap();
            needed(&permissions, &permissions.mcp_tools[0])
        };
        // Also the right to administer the plugin, and for a tool that only reads the one to write.
        let everything = (all.map(str::to_owned).to_vec(), vec![DataClass::Revenue]);
        for tool in [
            json!({"name": "counters.get", "access": "read"}),
            json!("counters.add"),
        ] {
            assert_eq!(of(tool), everything);
        }
        let less = ["notes:write", "counters:write", "dc:revenue"];
        let tool = json!({"name": "counters.note", "access": "write", "scopes": less});
        assert_eq!(of(tool), (less.map(str::to_owned).to_vec(), vec![]));
    }

    #[test]
    fn an_agent_under_review_uses_only_tools_that_file_proposals() {
        let tool = tool();
        let may = |policy: Option<PolicyMode>, asks_review| {
            let rules = policy.map(|mode| WritePolicies::new().with(PolicyKey::Any, mode));
            may_write(&tool, &cx(rules), asks_review).is_ok()
        };
        for (policy, plain, asks_review) in [
            (None, true, true),
            (Some(PolicyMode::Direct), true, true),
            (Some(PolicyMode::Review), false, true),
            (Some(PolicyMode::RecordOnly), false, true),
            (Some(PolicyMode::Deny), false, false),
        ] {
            assert_eq!(may(policy, false), plain, "{policy:?}");
            assert_eq!(may(policy, true), asks_review, "{policy:?}");
        }
    }

    /// Whoever may change notes may not change counters for that, and the other way round.
    #[test]
    fn the_rule_for_the_plugins_own_module_decides() {
        for scopes in [
            ["notes:write", "counters:write"],
            ["counters:write", "notes:write"],
        ] {
            let mut both = tool();
            both.scopes = scopes.map(str::to_owned).to_vec();
            both.changes = changed_modules("counters", &both.scopes);
            let may = |own, notes| {
                let scope = |s: &str| PolicyKey::Scope(s.parse().unwrap());
                let rules = WritePolicies::new()
                    .with(scope("counters:write"), own)
                    .with(scope("notes:write"), notes);
                may_write(&both, &cx(Some(rules)), false).is_ok()
            };
            assert!(!may(PolicyMode::Deny, PolicyMode::Direct));
            assert!(!may(PolicyMode::Review, PolicyMode::Direct));
            assert!(may(PolicyMode::Direct, PolicyMode::Review));
            assert!(!may(PolicyMode::Direct, PolicyMode::Deny), "{scopes:?}");
        }
    }
}
