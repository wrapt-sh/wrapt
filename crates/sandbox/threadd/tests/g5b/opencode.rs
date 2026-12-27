//! OpenCode's console (OS5c-2): the terminal in the window, our agent driver behind it.
use super::*;
use secrecy::ExposeSecret;
use std::sync::Mutex;
use tokio::time::Instant;
use wrapt_threadd::driver::tui::{Config, Console, TmuxTui};

const CONVERSATION: &str = "fictional-codex-thread"; // the id the fake driver gives a new session

#[derive(Default)]
struct Window {
    calls: Mutex<Vec<Vec<String>>>,
    dead: std::sync::atomic::AtomicBool,
}
impl Window {
    /// The last command the window was replaced with: `exec-agent` (and its ticket) or `agent-window`.
    fn shows(&self) -> Vec<String> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .rfind(|a| a[0] == "respawn-window")
            .map(|a| a[6..].to_vec())
            .unwrap_or_default()
    }
    fn typed(&self) -> bool {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .any(|a| a[0] == "send-keys")
    }
}
impl Console for Window {
    fn available(&self) -> bool {
        true
    }
    fn run(
        &self,
        argv: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String, wrapt_threadd::Error>> + Send + '_>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(argv.clone());
            if argv[0] == "respawn-window" {
                self.dead.store(false, Ordering::SeqCst);
            }
            Ok(if argv[0] == "list-panes" {
                format!(
                    "agent\t%1\t42\t{}\n",
                    u8::from(self.dead.load(Ordering::SeqCst))
                )
            } else {
                String::new()
            })
        })
    }
    fn last_activity(
        &self,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Option<Instant>> + Send + '_>> {
        Box::pin(async { None })
    }
}

/// An OpenCode thread on a local model, so without an account.
async fn thread(mut behavior: Value, patch: Value) -> (Wrapt, Arc<Window>) {
    behavior["stop_timeout_ms"] = 10_000.into();
    let mut binding = json!({"model":"ollama/stub:latest","account":"none","seat":null});
    for (key, value) in patch.as_object().unwrap() {
        binding[key] = value.clone();
    }
    let window = Arc::new(Window::default());
    let console = window.clone();
    let h = Wrapt::with_binding("opencode", behavior, binding, move |settings, agent| {
        Arc::new(TmuxTui::with_console(
            settings,
            agent,
            console,
            Config {
                poll_interval: Duration::from_millis(5),
                settled: Duration::from_millis(30),
                open_timeout: Duration::from_secs(5),
                ..Config::default()
            },
        ))
    })
    .await;
    (h, window)
}
async fn console(h: &mut Wrapt) {
    assert_eq!(
        h.switch(DriverMode::Console).await.outcome,
        CommandOutcome::Ok
    );
    assert_eq!(h.driver.handle.mode(), LockState::Console);
}
async fn chat(h: &mut Wrapt) {
    assert_eq!(h.switch(DriverMode::Chat).await.outcome, CommandOutcome::Ok);
}
fn stored(h: &Wrapt, kind: &str) -> Vec<Value> {
    let mut events = h.service.handle.outbox.pending();
    events.retain(|e| e["kind"] == kind);
    events
}
/// What the driver emits for a console event; `console` is added by the fake or the test.
#[allow(clippy::needless_pass_by_value)]
fn event(id: u8, kind: &str, data: Value) -> Value {
    let event = json!({"event_id":format!("0190a1b2-0000-5000-8000-0000000000{id:02}"),"at":"2026-12-20T10:00:00Z",
        "turn":"tu_console","origin":"console","kind":kind,"data":data});
    json!({"t":"event","event":event})
}
fn ids(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn the_terminal_runs_on_our_driver_before_the_first_message_and_gets_no_secret() {
    let (mut h, window) = thread(json!({}), json!({})).await;
    h.driver.handle.start_agent().await.unwrap();
    console(&mut h).await;
    let starts = h.starts();
    assert_eq!(starts.len(), 2);
    assert!(starts[0].get("console").is_none());
    assert!(uuid::Uuid::parse_str(starts[1]["console"].as_str().unwrap()).is_ok());
    assert_eq!(starts[1]["consoles"], json!({"held":[],"delivered":[]}));
    let shown = window.shows();
    assert_eq!(shown[0], "exec-agent");
    let spec = wrapt_threadd::exec_agent::fetch(&h.cfg.run_dir, &shown[1])
        .await
        .unwrap();
    assert_eq!(
        spec.argv,
        ["/opt/fictional/opencode", "--session", CONVERSATION]
    );
    assert_eq!(spec.cwd, std::path::Path::new("/fictional/terminal"));
    assert_eq!(
        spec.env["OPENCODE_SERVER_PASSWORD"].expose_secret(),
        "fictional-guard"
    );
    // The environment every agent process gets, and neither an account's secret nor a token.
    assert!(spec.env.contains_key("HOME") && spec.env.contains_key("PATH"));
    for value in spec.env.values() {
        for secret in [
            "fictional-wrapt-token",
            "fictional-acme-token",
            "fictional-claude-seat",
        ] {
            assert!(!value.expose_secret().contains(secret));
        }
    }
    // The conversation the driver named is the thread's, for the next start too.
    let record: Value =
        serde_json::from_slice(&std::fs::read(h.cfg.run_dir.join("driver.json")).unwrap()).unwrap();
    assert_eq!(
        record,
        json!({"driver":"console","agent":"opencode","session_id":CONVERSATION})
    );
    chat(&mut h).await;
    let last = h.starts().pop().unwrap();
    assert_eq!(last["session"], CONVERSATION);
    assert_eq!(last["resume"], true);
    assert_eq!(window.shows()[0], "agent-window");
    assert!(!window.typed(), "nothing is typed into the terminal");
    h.finish().await;
}

/// ADR-0118: an account's API key is in the driver's environment only.
#[tokio::test]
async fn an_api_key_reaches_the_driver_and_not_the_terminal() {
    let mut seat = fixture("thread_binding")["seat"].clone();
    seat["fence"] = 3.into();
    seat["credential_type"] = "anthropic_api_key".into();
    let (mut h, window) = thread(
        json!({}),
        json!({"model":"anthropic/claude-sonnet-5-5","account":null,"seat":seat}),
    )
    .await;
    let driver = h.driver.handle.clone();
    let switch = tokio::spawn(async move { driver.request_switch(DriverMode::Console).await });
    h.peer.kind("need_seat").await;
    let mut delivery = fixture("seat_delivery");
    delivery["fence"] = 3.into();
    delivery["credential_type"] = "anthropic_api_key".into();
    delivery["secret"] = "fictional-api-key".into();
    h.peer.send(json!({"t":"seat","delivery":delivery})).await;
    assert_eq!(switch.await.unwrap().outcome, CommandOutcome::Ok);
    assert_eq!(fake_environment(&h).await["api_key"], true);
    let spec = wrapt_threadd::exec_agent::fetch(&h.cfg.run_dir, &window.shows()[1])
        .await
        .unwrap();
    assert!(!spec.env.contains_key("ANTHROPIC_API_KEY"));
    assert!(
        spec.env
            .values()
            .all(|v| !v.expose_secret().contains("fictional-api-key"))
    );
    h.finish().await;
}

#[tokio::test]
async fn a_chat_message_waits_until_the_console_is_idle() {
    let (mut h, window) = thread(json!({}), json!({})).await;
    h.driver.handle.start_agent().await.unwrap();
    console(&mut h).await;
    h.action(json!({"t":"state","busy":true})).await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    h.command(send("from the chat")).await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(window.shows()[0], "exec-agent", "the agent still works");
    h.action(json!({"t":"state","busy":false})).await;
    wait_for(|| h.driver.handle.mode() == LockState::Chat).await;
    wait_for(|| h.logs().iter().any(|v| v["t"] == "send")).await;
    assert!(!h.logs().iter().any(|v| v["t"] == "interrupt"));
    h.finish().await;
}

#[tokio::test]
async fn interrupt_and_continue_asks_the_driver() {
    let (mut h, window) = thread(json!({}), json!({})).await;
    h.driver.handle.start_agent().await.unwrap();
    console(&mut h).await;
    h.action(json!({"t":"state","busy":true})).await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    let driver = h.driver.handle.clone();
    let switch = tokio::spawn(async move {
        driver
            .request_switch_with_interrupt(DriverMode::Chat, true)
            .await
    });
    wait_for(|| h.logs().iter().any(|v| v["t"] == "interrupt")).await;
    h.action(json!({"t":"state","busy":false})).await;
    assert_eq!(switch.await.unwrap().outcome, CommandOutcome::Ok);
    assert!(!window.typed());
    h.finish().await;
}

#[tokio::test]
async fn closing_the_terminal_gives_the_agent_back_to_the_chat() {
    let (mut h, window) = thread(json!({}), json!({})).await;
    h.driver.handle.start_agent().await.unwrap();
    console(&mut h).await;
    h.action(json!({"t":"state","busy":true})).await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    window.dead.store(true, Ordering::SeqCst);
    wait_for(|| h.driver.handle.mode() == LockState::Chat).await;
    assert_eq!(h.starts().len(), 3);
    assert_eq!(h.logs().iter().filter(|v| v["t"] == "stop").count(), 2);
    h.finish().await;
}

/// The core sends the binding again with the id of a new conversation. A person who opens the console
/// in the thread's first seconds is not refused for that; another conversation is still a change.
#[tokio::test]
async fn the_binding_that_learns_the_new_conversation_does_not_stop_the_console_from_opening() {
    for (named, outcome) in [
        (CONVERSATION, CommandOutcome::Ok),
        ("ses_fictional0009", CommandOutcome::Failed),
    ] {
        let (mut h, _) = thread(json!({"console_delay_ms":400}), json!({})).await;
        h.driver.handle.start_agent().await.unwrap();
        let driver = h.driver.handle.clone();
        let switch = tokio::spawn(async move { driver.request_switch(DriverMode::Console).await });
        wait_for(|| h.starts().len() == 2).await;
        let mut binding = h.binding.clone();
        binding["session_id"] = named.into();
        h.peer.send(json!({"t":"binding","binding":binding})).await;
        barrier(&mut h.peer).await;
        assert_eq!(switch.await.unwrap().outcome, outcome, "{named}");
        h.finish().await;
    }
}

#[tokio::test]
async fn a_console_that_cannot_open_leaves_the_chat_with_the_agent_and_says_why() {
    let (mut h, window) = thread(
        json!({"console_fails":"OpenCode did not take ollama/stub:latest"}),
        json!({}),
    )
    .await;
    h.driver.handle.start_agent().await.unwrap();
    let result = h.switch(DriverMode::Console).await;
    assert_eq!(result.outcome, CommandOutcome::Failed);
    wait_for(|| h.driver.handle.mode() == LockState::Chat).await;
    assert_eq!(
        h.system_events("driver.switch.failed")[0]["data"]["text"],
        "Could not switch to console: OpenCode did not take ollama/stub:latest. Chat keeps the agent."
    );
    assert_ne!(window.shows().first().unwrap(), "exec-agent");
    h.finish().await;
}

#[tokio::test]
async fn the_last_lines_of_the_console_come_before_the_chat_and_its_opening_is_held_until_delivered()
 {
    let end = json!([event(1,"message.agent",json!({"msg_id":"m","text":"the last reply"})),{"t":"console_closed"}]);
    let (mut h, _) = thread(json!({"console_end":end}), json!({})).await;
    h.driver.handle.start_agent().await.unwrap();
    console(&mut h).await;
    let opening = h.starts()[1]["console"].as_str().unwrap().to_owned();
    chat(&mut h).await;
    let events = h.service.handle.outbox.pending();
    let at = |test: &dyn Fn(&Value) -> bool| events.iter().position(test).unwrap();
    let reply = at(&|e| e["data"]["text"] == "the last reply");
    let switched = events
        .iter()
        .rposition(|e| e["data"]["code"] == "driver.switched" && e["data"]["to"] == "chat")
        .unwrap();
    assert!(reply < switched);
    assert_eq!(
        h.starts()[2]["consoles"],
        json!({"held":[opening],"delivered":[]})
    );
    // The core has the events: the next start may forget the opening.
    let all: Vec<_> = events
        .iter()
        .map(|e| e["event_id"].as_str().unwrap().to_owned())
        .collect();
    h.service.handle.outbox.delivered(&all);
    console(&mut h).await;
    assert_eq!(
        h.starts()[3]["consoles"],
        json!({"held":[],"delivered":[opening]})
    );
    h.finish().await;
}

#[tokio::test]
async fn a_driver_that_dies_leaves_its_opening_to_be_read_again() {
    let (mut h, _) = thread(json!({}), json!({})).await;
    h.driver.handle.start_agent().await.unwrap();
    console(&mut h).await;
    let opening = h.starts()[1]["console"].as_str().unwrap().to_owned();
    let mut line = event(1, "message.user", json!({"text":"typed","attachments":[]}));
    line["console"] = opening.as_str().into();
    h.action(line).await;
    wait_for(|| stored(&h, "message.user").len() == 1).await;
    h.action(json!({"crash":true})).await;
    wait_for(|| h.driver.handle.mode() == LockState::Chat).await;
    assert_eq!(
        h.system_events("console.ended")[0]["data"]["text"],
        "OpenCode's console ended by itself. Chat has the agent."
    );
    // Not named: the driver finds it in the thread's home and reads it again.
    let consoles = h.starts()[2]["consoles"].clone();
    assert_eq!(
        (ids(&consoles["held"]), ids(&consoles["delivered"])),
        (vec![], vec![])
    );
    // What it recovers is no turn of the chat, so the chat is not busy; then it holds the opening.
    for line in [
        event(2, "turn.started", json!({})),
        event(3, "turn.completed", json!({"status":"interrupted"})),
        json!({"t":"console_closed"}),
    ] {
        let mut line = line;
        line["console"] = opening.as_str().into();
        h.action(line).await;
    }
    wait_for(|| stored(&h, "turn.completed").len() == 1).await;
    assert!(!h.driver.handle.snapshot().busy);
    console(&mut h).await;
    assert_eq!(
        h.starts()[3]["consoles"],
        json!({"held":[opening],"delivered":[]})
    );
    h.finish().await;
}

#[tokio::test]
async fn the_model_chosen_in_the_terminal_is_the_next_starts_until_the_binding_names_another() {
    let (mut h, _) = thread(json!({}), json!({"effort":"high"})).await;
    h.driver.handle.start_agent().await.unwrap();
    assert_eq!(
        (&h.starts()[0]["model"], &h.starts()[0]["effort"]),
        (&json!("ollama/stub:latest"), &json!("high"))
    );
    console(&mut h).await;
    h.action(event(1,"system",json!({"code":"model.changed","model":"ollama/other:latest","text":"From the next message: ollama/other:latest"}))).await;
    wait_for(|| !h.system_events("model.changed").is_empty()).await;
    chat(&mut h).await;
    let start = h.starts()[2].clone();
    assert_eq!(start["model"], "ollama/other:latest");
    assert!(
        start.get("effort").is_none(),
        "no effort is the model's own"
    );
    let mut binding = h.binding.clone();
    binding["model"] = "ollama/third:latest".into();
    h.peer.send(json!({"t":"binding","binding":binding})).await;
    barrier(&mut h.peer).await;
    console(&mut h).await;
    let start = h.starts()[3].clone();
    assert_eq!(
        (&start["model"], &start["effort"]),
        (&json!("ollama/third:latest"), &json!("high"))
    );
    h.finish().await;
}

#[tokio::test]
async fn a_model_chosen_on_the_thread_while_the_console_has_the_agent_is_the_chats() {
    let (mut h, _) = thread(json!({}), json!({})).await;
    h.driver.handle.start_agent().await.unwrap();
    console(&mut h).await;
    h.action(event(
        1,
        "system",
        json!({"code":"model.changed","model":"ollama/other:latest","effort":"low","text":"x"}),
    ))
    .await;
    wait_for(|| !h.system_events("model.changed").is_empty()).await;
    // Back to the binding's own model, so the binding does not change.
    let r = h
        .command(set_model("ollama/stub:latest", None, false))
        .await;
    assert_eq!(r.outcome, CommandOutcome::Ok);
    chat(&mut h).await;
    assert_eq!(h.starts()[2]["model"], "ollama/stub:latest");
    h.finish().await;
}

#[tokio::test]
async fn stopping_the_thread_ends_the_console_and_its_driver() {
    let (mut h, window) = thread(json!({}), json!({})).await;
    h.driver.handle.start_agent().await.unwrap();
    console(&mut h).await;
    h.action(json!({"t":"state","busy":true})).await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    assert_eq!(
        h.command(DriverCommandBody::Stop).await.outcome,
        CommandOutcome::Ok
    );
    assert_eq!(h.driver.handle.mode(), LockState::None);
    assert_eq!(window.shows()[0], "agent-window");
    assert_eq!(h.logs().iter().filter(|v| v["t"] == "stop").count(), 2);
    assert!(!h.driver.handle.snapshot().busy);
    h.finish().await;
}
