//! Template variables and content-free call attribution.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use wrapt_core::principal::DataClass;

/// One call's template variables, restricted classes and attribution references.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CallInput {
    /// Template variables as an object; the renderer validates declared and required names.
    pub variables: Map<String, Value>,
    /// Restricted classes in the input, checked against the route before any request.
    pub classes: Vec<DataClass>,
    /// Source references retained in provenance and the content-free call record.
    pub input_refs: Vec<String>,
    /// The entity the call is about.
    pub subject_ref: Option<String>,
    /// The loop or workflow run responsible for the call.
    pub run_ref: Option<String>,
    /// The thread responsible for the call.
    pub thread_ref: Option<String>,
}
