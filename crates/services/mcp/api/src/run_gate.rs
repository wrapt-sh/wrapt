//! [`RunToolGate`]: the run-aware hook of the gateway for sandbox loop runs (AG6d D13).
//!
//! A VM agent's MCP calls go through the gateway, not through Loops' in-process toolbelt, so the
//! run's limits, outputs, test-run capture and access re-check would be skipped. The gateway
//! calls this port, when a module registered one, for every `tools/call` whose principal is a
//! loop-run agent bound to a sandbox. The implementation lives in the Loops module.

use async_trait::async_trait;
use serde_json::Value;
use wrapt_core::{Ctx, ErrorCode};

use crate::call::ToolOutput;
use crate::error::ToolError;
use crate::invoke::ToolInfo;
use crate::spec::ToolSpec;

/// What [`RunToolGate::before_call`] decided.
#[derive(Debug, Clone, PartialEq)]
pub enum GateDecision {
    /// Run the tool.
    Dispatch,
    /// Answer with this value and run nothing (a test run's write, a repeated effect).
    Answer(Value),
}

/// The gateway's per-call hook for sandbox loop runs.
#[wrapt_core::contract(
    in_process = "the tool gateway asks the owner of a run, both are parts of the server"
)]
#[async_trait]
pub trait RunToolGate: Send + Sync {
    /// Called before the tool runs (after the tool is known visible to the caller).
    ///
    /// # Errors
    /// A refusal: the call is not made and the error is the tool's result.
    async fn before_call(
        &self,
        cx: &Ctx,
        run_ref: &str,
        spec: &ToolSpec,
        args: &Value,
    ) -> Result<GateDecision, ToolError>;

    /// Called after a dispatched call ended, with its result or error. Not called when
    /// `before_call` answered or refused. Best effort: it cannot change the result.
    async fn after_call(
        &self,
        cx: &Ctx,
        run_ref: &str,
        spec: &ToolSpec,
        args: &Value,
        outcome: &Result<ToolOutput, ToolError>,
    );

    /// Called for a `tools/call` of a sandbox loop run whose name is a proxied tool of a service
    /// plugin (PL8-5), before the gateway decides whether the tool exists for the caller.
    /// `tool` is the tool as the caller sees it, or `None` when no source offers the name or the
    /// tool is hidden from the caller. Lets the gate refuse by what the run declared (a refusal
    /// is the call's tool error) without learning what a hidden name is. The default accepts.
    ///
    /// # Errors
    /// A refusal: the call is not made and the error is the tool's result.
    async fn check_proxied(
        &self,
        cx: &Ctx,
        run_ref: &str,
        wire_name: &str,
        tool: Option<&ToolInfo>,
    ) -> Result<(), ToolError> {
        let _ = (cx, run_ref, wire_name, tool);
        Ok(())
    }

    /// The proxied twin of [`RunToolGate::before_call`], called after the gateway's common checks
    /// (validation, data classes, deny policy, rate charge). The default refuses: a gate that
    /// does not know about plugin tools must not let a sandbox run call them.
    ///
    /// # Errors
    /// A refusal: the call is not made and the error is the tool's result.
    async fn before_proxied_call(
        &self,
        cx: &Ctx,
        run_ref: &str,
        tool: &ToolInfo,
        args: &Value,
    ) -> Result<GateDecision, ToolError> {
        let _ = (cx, run_ref, tool, args);
        Err(ToolError::new(
            ErrorCode::Forbidden,
            "plugin tools are not available to this run",
        ))
    }

    /// The proxied twin of [`RunToolGate::after_call`]. Not called when `before_proxied_call`
    /// answered or refused. The default does nothing.
    async fn after_proxied_call(
        &self,
        cx: &Ctx,
        run_ref: &str,
        tool: &ToolInfo,
        args: &Value,
        outcome: &Result<ToolOutput, ToolError>,
    ) {
        let _ = (cx, run_ref, tool, args, outcome);
    }
}
