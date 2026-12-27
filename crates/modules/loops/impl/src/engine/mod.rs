//! The run engine: admission, the run workflow and every way a run ends (AG7 D1, D3 to D5, D15).
//!
//! A run is one ADR-0007 workflow of kind `loops.execute.<body id>`. The engine owns `prepare`,
//! `finish` and the compensation `abort`; a [`RunBody`] supplies the steps in between.

pub(crate) mod access;
mod admit;
mod body;
mod cancel;
mod cx;
mod error;
mod event_fire;
mod events;
mod finish;
mod fire;
pub(crate) mod grant;
mod read;
mod reconcile;
mod report;
mod run_gate;
mod sandbox;
mod start;
mod store;
mod workflow;
mod writer;

pub use body::{ABORT, Bodies, BodyNext, FINISH, PREPARE, RunBody, RunData};
pub use cx::{RunCx, TriggerContext};
pub use error::RunError;
pub use grant::grant_parts;
pub use run_gate::LoopsRunGate;
pub use workflow::LoopWorkflow;
pub use writer::{MAX_PREVIEW_BYTES, RunWriter, Written, bounded_preview, effect_key};

pub(crate) use cancel::{cancel_loop_runs, cancel_run};
pub(crate) use cx::worker_agent_cx;
pub(crate) use event_fire::fan_out_event;
pub(crate) use fire::{FireArgs, fire};
pub(crate) use read::{get_run, list_reviews, list_runs, run_events};
pub(crate) use reconcile::{reconcile, stop_host};
pub(crate) use report::report_run;
pub(crate) use sandbox::sandbox_finished;
pub(crate) use start::start_run;
pub(crate) use store::append_event;
pub(crate) use writer::{
    Charge, DEFAULT_PROPOSALS, DEFAULT_TASK_CREATES, DEFAULT_TOOL_CALLS, Outcome, Spec,
    charge_tool_call_in, insert_output, written_of,
};
