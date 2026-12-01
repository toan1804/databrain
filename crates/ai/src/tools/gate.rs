use serde_json::Value;

use super::{Caller, ToolContext, mcp_ask_help};
use crate::policy::Decision;
use crate::types::{AiError, Result};

/// Over MCP, who stands in for DataBrain's question: the client's own tool
/// approval where every connection that asks accepts it, else the user
/// through the client (elicitation).
pub(super) struct McpApprovers<'a> {
    /// Every connection that asks accepts the client's approval.
    pub client_approves: bool,
    /// The connections that would have to accept it, as the guide names
    /// them ([`super::connection_label`]).
    pub help_for: &'a [String],
}

impl ToolContext {
    /// Ask about `tool` as `decision` says; audited on `on`, the connection
    /// it works on.
    pub(super) async fn gate(&self, tool: &str, on: &str, decision: Decision, summary: &str, detail: &Value) -> Result<Value> {
        // The guide is for an MCP client whose approval doesn't count: the
        // connections are read only then.
        let name = if self.caller == Caller::Mcp && !self.profile.ai_policy.mcp_client_approves {
            let all = self.engine.workspace().list_connections().unwrap_or_default();
            super::connection_label(&self.profile, &all)
        } else {
            format!("\"{}\"", self.profile.name)
        };
        let name = [name];
        let approvers = McpApprovers { client_approves: self.profile.ai_policy.mcp_client_approves, help_for: &name };
        self.gate_as(tool, on, decision, summary, detail, &approvers).await
    }

    /// [`Self::gate`] with, over MCP, `approvers` in place of the call's
    /// connection (a combined query's parts' connections).
    pub(super) async fn gate_as(&self, tool: &str, on: &str, decision: Decision, summary: &str, detail: &Value, approvers: &McpApprovers<'_>) -> Result<Value> {
        // What only the user may approve says so to the host, so nothing
        // approves it for them (the app's Auto-approve).
        let only_user = matches!(decision, Decision::Confirm(_));
        let asked = match detail {
            Value::Object(m) if only_user => {
                let mut m = m.clone();
                m.insert("only_user".into(), Value::Bool(true));
                Value::Object(m)
            }
            _ => detail.clone(),
        };
        let detail = &asked;
        match decision {
            Decision::Allow => {
                self.audit_on(on, tool, detail, "allowed", None);
                Ok(detail.clone())
            }
            Decision::Deny(reason) => Err(AiError::Policy(reason)),
            Decision::Confirm(reason) if self.caller == Caller::Mcp => {
                self.audit_on(on, tool, detail, "blocked", Some(&reason));
                Err(AiError::Policy(format!("{reason}. Only the user can approve this, in DataBrain's assistant; an MCP client can't")))
            }
            Decision::Ask(reason) | Decision::Confirm(reason) => {
                if self.caller == Caller::Mcp {
                    // The connection accepts the client's own tool approval:
                    // the call already went through it, so DataBrain doesn't
                    // ask again (whatever "AI may run queries" says).
                    if approvers.client_approves {
                        self.audit_on(on, tool, detail, "approved by MCP client", Some(&reason));
                        return Ok(detail.clone());
                    }
                    if !self.host.can_ask() {
                        self.audit_on(on, tool, detail, "blocked", Some(&reason));
                        return Err(AiError::Policy(format!(
                            "{reason}. DataBrain asks the user before this, and {}. {}",
                            self.host.cannot_ask_reason(),
                            mcp_ask_help(approvers.help_for)
                        )));
                    }
                }
                // Stop ends the wait for the user's answer at once.
                let question = format!("{reason}. {summary}");
                let answer = tokio::select! {
                    a = self.host.approve(tool, &question, detail) => a,
                    _ = self.cancel.cancelled() => {
                        self.audit_on(on, tool, detail, "denied", Some("stopped"));
                        return Err(AiError::Cancelled);
                    }
                };
                match answer {
                    Some(v) => {
                        self.audit_on(on, tool, &v, "approved", None);
                        Ok(v)
                    }
                    // The question went out but no answer came back (the client
                    // didn't show it, or went away): say so, not "declined".
                    None if self.caller == Caller::Mcp && !self.host.can_ask() => {
                        self.audit_on(on, tool, detail, "denied", Some("no answer"));
                        Err(AiError::Policy(format!(
                            "{reason}. DataBrain asked the user through this MCP client, but {}. {}",
                            self.host.cannot_ask_reason(),
                            mcp_ask_help(approvers.help_for)
                        )))
                    }
                    None => {
                        self.audit_on(on, tool, detail, "denied", None);
                        Err(AiError::Policy("the user declined".into()))
                    }
                }
            }
        }
    }
}
