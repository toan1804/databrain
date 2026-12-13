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
    /// them ([`super::connection_label`]): asked for only when a refusal
    /// shows the guide.
    pub help_for: &'a (dyn Fn() -> Vec<String> + Send + Sync),
}

impl ToolContext {
    /// Ask about `tool` as `decision` says; audited on `on`, the connection
    /// it works on.
    pub(super) async fn gate(&self, tool: &str, on: &str, decision: Decision, summary: &str, detail: &Value) -> Result<Value> {
        // The connections are read only when the guide is shown.
        let name = || vec![super::connection_label(&self.profile, &self.engine.workspace().list_connections().unwrap_or_default())];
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
        // For the trace: the card, when it was asked and answered, by whom.
        let kind = if only_user {
            "confirm"
        } else if detail.get("combined").and_then(Value::as_bool) == Some(true) {
            "combined"
        } else {
            "ask"
        };
        let asked_at = crate::trace::now_ms();
        let approval = |by: &str, approved: Option<&Value>| {
            let proposed = detail.get("sql").and_then(Value::as_str);
            let ran = approved.and_then(|v| v.get("sql")).and_then(Value::as_str);
            let edited = ran.is_some() && ran != proposed;
            let record = serde_json::json!({
                "kind": kind,
                "question": summary,
                "asked_at": asked_at,
                "answered_at": crate::trace::now_ms(),
                "by": by,
                "edited": edited,
                "proposed_sql": if edited { proposed } else { None },
                "approved_sql": if edited { ran } else { None },
            });
            super::note(|r| r.approval = Some(record));
        };
        match decision {
            Decision::Allow => {
                self.audit_on(on, tool, detail, "allowed", None);
                Ok(detail.clone())
            }
            Decision::Deny(reason) => Err(AiError::Policy(reason)),
            Decision::Confirm(reason) if self.caller == Caller::Mcp => {
                approval("blocked", None);
                self.audit_on(on, tool, detail, "blocked", Some(&reason));
                Err(AiError::Policy(format!("{reason}. Only the user can approve this, in DataBrain's assistant; an MCP client can't")))
            }
            Decision::Ask(reason) | Decision::Confirm(reason) => {
                if self.caller == Caller::Mcp {
                    // The connection accepts the client's own tool approval:
                    // the call already went through it, so DataBrain doesn't
                    // ask again (whatever "AI may run queries" says).
                    if approvers.client_approves {
                        approval("mcp_client", None);
                        self.audit_on(on, tool, detail, "approved by MCP client", Some(&reason));
                        return Ok(detail.clone());
                    }
                    if !self.host.can_ask() {
                        approval("blocked", None);
                        self.audit_on(on, tool, detail, "blocked", Some(&reason));
                        return Err(AiError::Policy(format!(
                            "{reason}. DataBrain asks the user before this, and {}. {}",
                            self.host.cannot_ask_reason(),
                            mcp_ask_help(&(approvers.help_for)())
                        )));
                    }
                }
                // Stop ends the wait for the user's answer at once.
                let question = format!("{reason}. {summary}");
                let answer = tokio::select! {
                    a = self.host.approve(tool, &question, detail) => a,
                    _ = self.cancel.cancelled() => {
                        approval("stopped", None);
                        self.audit_on(on, tool, detail, "denied", Some("stopped"));
                        return Err(AiError::Cancelled);
                    }
                };
                match answer {
                    Some(mut v) => {
                        // Auto-approve's answer says so (the app's host): a record
                        // only, never read to decide; taken off the arguments.
                        let auto = v.as_object_mut().and_then(|m| m.remove("__auto")).and_then(|a| a.as_bool()) == Some(true);
                        approval(
                            if auto {
                                "auto"
                            } else if self.caller == Caller::Mcp {
                                "mcp_user"
                            } else {
                                "user"
                            },
                            Some(&v),
                        );
                        self.audit_on(on, tool, &v, "approved", None);
                        Ok(v)
                    }
                    // The question went out but no answer came back (the client
                    // didn't show it, or went away): say so, not "declined".
                    None if self.caller == Caller::Mcp && !self.host.can_ask() => {
                        approval("no_answer", None);
                        self.audit_on(on, tool, detail, "denied", Some("no answer"));
                        Err(AiError::Policy(format!(
                            "{reason}. DataBrain asked the user through this MCP client, but {}. {}",
                            self.host.cannot_ask_reason(),
                            mcp_ask_help(&(approvers.help_for)())
                        )))
                    }
                    None => {
                        approval("declined", None);
                        self.audit_on(on, tool, detail, "denied", None);
                        Err(AiError::Policy("the user declined".into()))
                    }
                }
            }
        }
    }
}
