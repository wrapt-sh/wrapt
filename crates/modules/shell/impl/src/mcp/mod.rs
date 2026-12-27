//! Shell-owned MCP toolsets (ADR-0012, MCP2).

mod comments;
mod inbox;
pub(crate) mod inbox_types;
pub(crate) mod ledger;
mod review;
mod shape;

use crate::LateDeps;
use std::sync::Arc;
use wrapt_mcp_api::{Access, ToolSpec, Toolset};

/// Builds the Comments, Inbox and Review tools over the shell cell filled in every role.
#[must_use]
#[allow(clippy::needless_pass_by_value)]
pub fn mcp_tools(late: LateDeps) -> Vec<ToolSpec> {
    let mut tools: Vec<_> = [false, true].into_iter().map(|write| {
        let late = late.clone();
        ToolSpec {
            name: if write { "comments.create" } else { "comments.list" },
            title: if write { "Create comment" } else { "List comments" },
            description: if write {
                "comment, reply, discussion, mention, post. Post Markdown on a readable subject such as T-205 or N-4, with the same mentions, Inbox notifications and activity as REST. Agent authors retain their source and on-behalf-of person. Agents need a direct comments:write policy; record_only records without writing. Other review policies require a person to post. Reuse idempotency_key only with the identical request."
            } else {
                "comments, discussion, replies, read, list. Read a subject's comment thread, oldest first, with named authors and untrusted bodies. The caller must be able to read the subject. limit defaults to 20, maximum 100. Follow next_cursor to continue after the last returned comment. Complete JSON fits 24,000 characters."
            },
            toolset: Toolset::Comments,
            access: if write { Access::Write } else { Access::Read },
            scopes: if write { &["comments:write"] } else { &["comments:read"] },
            data_classes: &[], external_channel: false, untrusted_output: true, run_scoped: false,
            input: if write { comments::create_schema } else { comments::list_schema },
            output: if write { comments::created_schema } else { comments::page_schema },
            always_load: false, expensive: false,
            handler: Arc::new(move |call| {
                let late = late.clone();
                Box::pin(async move {
                    let deps = late.get().ok_or_else(|| wrapt_mcp_api::ToolError::new(wrapt_core::ErrorCode::ServiceUnavailable, "Comments is not available yet"))?;
                    if write { comments::create(deps, call).await } else { comments::list(deps, call).await }
                })
            }),
        }
    }).collect();
    tools.extend(inbox::tools(&late));
    tools.extend(review::tools(&late));
    tools
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[tokio::test]
    async fn unfilled_tools_fail_closed_and_specs_follow_d2() {
        for tool in mcp_tools(LateDeps::new()) {
            assert!(matches!(
                tool.toolset,
                Toolset::Comments | Toolset::Inbox | Toolset::Review
            ));
            assert!(tool.untrusted_output && tool.data_classes.is_empty());
            assert!(!tool.always_load && !tool.external_channel && !tool.expensive);
            assert!(tool.description.chars().count() <= 1000);
            let error = (tool.handler)(wrapt_mcp_api::ToolCall {
                cx: wrapt_core::Ctx::system(
                    "mcp.comments.test",
                    Arc::new(wrapt_core::time::SystemClock),
                ),
                args: serde_json::json!({}),
            })
            .await
            .unwrap_err();
            assert_eq!(error.code, wrapt_core::ErrorCode::ServiceUnavailable);
        }
    }
}
