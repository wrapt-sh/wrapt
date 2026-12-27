//! Hooks are an event source only for the console owner and its tracked session.

use super::{Activity, Actor, LockState};
use crate::hooks::HookEvent;
use serde_json::{Value, json};

impl Actor {
    pub(super) fn hook(&mut self, hook: &HookEvent) {
        let _ = self.activity.send(Activity::Hook(hook.clone()));
        if self.view.mode != LockState::Console
            && !(self.tui_owned
                && self.view.mode
                    == LockState::Switching {
                        to: super::DriverMode::Chat,
                    })
        {
            return;
        }
        let Some(session) = self.agent.archive().tracked() else {
            return;
        };
        let payload = &hook.payload;
        let codex = hook.event == "codex-notify";
        if (codex && session.agent != "codex") || (!codex && session.agent != "claude") {
            return;
        }
        let id = payload[if codex { "thread-id" } else { "session_id" }].as_str();
        if id != Some(session.session_id.as_str()) {
            return;
        }
        match hook.event.as_str() {
            "UserPromptSubmit" => {
                self.console_turn = Some(format!("tu_{}", uuid::Uuid::new_v4()));
                self.console_event(
                    "message.user",
                    json!({"text":payload["prompt"].as_str().unwrap_or(""),"attachments":[]}),
                );
                self.console_event("turn.started", json!({}));
            }
            "PreToolUse" => {
                let name = payload["tool_name"].as_str().unwrap_or("unknown");
                let mut data = json!({"call_id":payload["tool_use_id"].as_str().unwrap_or("unknown"),"name":name,"family":tool_family(name),"input":payload["tool_input"]});
                if let Some(mcp) = name.strip_prefix("mcp__")
                    && let Some((server, tool)) = mcp.split_once("__")
                {
                    data["server"] = server.into();
                    if matches!(
                        server,
                        "workplace"
                            | "plugin_workplace_workplace"
                            | "plugin:workplace:workplace"
                            // An image built before the rename (ADR-0113, removed in RN2).
                            | "harness"
                            | "plugin_harness_harness"
                            | "plugin:harness:harness"
                    ) {
                        data["module"] = tool.split(['.', '_']).next().unwrap_or(tool).into();
                    }
                }
                self.console_event("tool.started", data);
            }
            "PostToolUse" => {
                let response = &payload["tool_response"];
                let mut data = json!({"call_id":payload["tool_use_id"].as_str().unwrap_or("unknown"),"status":if response["is_error"]==true {"error"}else{"ok"}});
                if let Some(output) = response.as_str() {
                    data["output"] = output.into();
                } else if let Some(output) = response["stdout"].as_str() {
                    data["output"] = output.into();
                }
                self.console_event("tool.completed", data);
            }
            "Stop" | "codex-notify" => {
                if codex
                    && payload["type"]
                        .as_str()
                        .is_some_and(|t| t != "agent-turn-complete")
                {
                    return;
                }
                let text = payload[if codex {
                    "last-assistant-message"
                } else {
                    "last_assistant_message"
                }]
                .as_str()
                .unwrap_or("");
                self.console_event(
                    "message.agent",
                    json!({"msg_id":uuid::Uuid::new_v4(),"text":text}),
                );
                self.console_event("turn.completed", json!({"status":"done"}));
                self.console_turn = None;
            }
            _ => {}
        }
    }
    fn console_event(&self, kind: &str, data: Value) {
        self.event("console", kind, data, self.console_turn.as_deref());
    }
}

fn tool_family(name: &str) -> &'static str {
    if name.starts_with("mcp__") {
        return "mcp";
    }
    match name {
        "Bash" => "shell",
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => "edit",
        "Read" | "Glob" | "LS" => "read",
        "Grep" => "search",
        "WebSearch" | "WebFetch" => "web",
        "Task" | "Agent" => "subagent",
        _ => "other",
    }
}
