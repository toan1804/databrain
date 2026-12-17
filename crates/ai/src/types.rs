//! Provider-neutral chat types.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    /// Result of a tool call (sent back to the model).
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// JSON object.
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(default)]
    pub text: String,
    /// Tool calls requested by the assistant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// For `Role::Tool`: the call this result answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self { role: Role::User, text: text.into(), tool_calls: vec![], tool_call_id: None, tool_name: None }
    }
    pub fn assistant(text: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self { role: Role::Assistant, text: text.into(), tool_calls, tool_call_id: None, tool_name: None }
    }
    pub fn tool(call: &ToolCall, content: impl Into<String>) -> Self {
        Self { role: Role::Tool, text: content.into(), tool_calls: vec![], tool_call_id: Some(call.id.clone()), tool_name: Some(call.name.clone()) }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments object.
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, Default)]
pub struct ChatRequest {
    pub model: String,
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    /// How much a reasoning model may think before it answers.
    pub reasoning: ReasoningEffort,
}

/// How much a model that reasons may do so before answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReasoningEffort {
    /// What the provider does by default (nothing is sent).
    #[default]
    Default,
    /// As little as the provider allows, for a short answer that must come
    /// fast (inline completion): `reasoning_effort: "low"` (OpenAI and
    /// OpenAI-compatible servers), `reasoning.effort` (OpenRouter), Gemini's
    /// smallest thinking budget or level. Anthropic thinks only when asked,
    /// so nothing is sent there. A model that can't be told reasons as usual.
    Least,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    TextDelta(String),
    /// The model's reasoning ("thinking") as the provider sends it: not part
    /// of the answer. Reasoning counts toward the output tokens, so a short
    /// limit can end a reply here, before any text.
    Reasoning(String),
    /// A complete tool call (adapters assemble streamed argument deltas).
    ToolCall(ToolCall),
    Usage {
        input: u32,
        output: u32,
    },
    Done {
        stop_reason: String,
    },
    /// What the provider said about the request, for the trace: sent any
    /// number of times (from the response's headers, then its body), merged
    /// ([`ModelReport::merge`]). A field the API doesn't give stays empty.
    Report(ModelReport),
}

/// What a provider reports about one model request (docs/design/ai-and-query-trace.md §3.5).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct ModelReport {
    /// The provider's id for the request, to quote to its support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub request_id: Option<String>,
    /// The model that answered (a router or an alias may pick another).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub output_tokens: Option<u32>,
    /// Input tokens read from the provider's prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cached_input_tokens: Option<u32>,
    /// Thinking tokens (billed as output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reasoning_tokens: Option<u32>,
    /// What the request cost, when the provider says (OpenRouter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cost: Option<f64>,
    /// Requests and tokens left in the provider's rate limit window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub requests_remaining: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tokens_remaining: Option<u64>,
}

impl ModelReport {
    /// Fold a later report in: what it says wins.
    pub fn merge(&mut self, r: ModelReport) {
        macro_rules! take {
            ($($f:ident),*) => { $( if r.$f.is_some() { self.$f = r.$f; } )* };
        }
        take!(request_id, model, input_tokens, output_tokens, cached_input_tokens, reasoning_tokens, cost, requests_remaining, tokens_remaining);
    }

    /// The request id and rate limits in a response's headers (each
    /// provider's names; one that isn't there stays empty).
    pub fn from_headers(h: &reqwest::header::HeaderMap) -> ModelReport {
        let get =
            |names: &[&str]| names.iter().find_map(|n| h.get(*n).and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string));
        let num = |names: &[&str]| get(names).and_then(|v| v.parse::<u64>().ok());
        ModelReport {
            // OpenAI, Azure (apim-request-id), Anthropic (request-id).
            request_id: get(&["x-request-id", "apim-request-id", "request-id"]),
            requests_remaining: num(&["x-ratelimit-remaining-requests", "anthropic-ratelimit-requests-remaining"]),
            tokens_remaining: num(&["x-ratelimit-remaining-tokens", "anthropic-ratelimit-tokens-remaining"]),
            ..Default::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == ModelReport::default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ts_rs::TS)]
#[ts(export)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub name: Option<String>,
}

/// Account budget a provider reports (credits, prepaid balance, key limit).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default, ts_rs::TS)]
#[ts(export)]
pub struct Budget {
    /// Plan or key name ("KIRO POWER", "Free tier").
    pub plan: Option<String>,
    pub meters: Vec<BudgetMeter>,
    /// When the allowance renews (YYYY-MM-DD), if it does.
    pub resets_on: Option<String>,
    /// Where to see details or buy more.
    pub manage_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default, ts_rs::TS)]
#[ts(export)]
pub struct BudgetMeter {
    pub label: String,
    /// Spent so far (this cycle, or ever when nothing resets).
    pub used: Option<f64>,
    /// Allowance; `None` = no limit (or not reported).
    pub limit: Option<f64>,
    /// Left to spend, when the provider says so directly (balances).
    pub remaining: Option<f64>,
    /// "credits", "USD", "CNY"…
    pub unit: String,
}

pub(crate) fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

#[derive(Debug, Clone, thiserror::Error, Serialize, ts_rs::TS)]
#[ts(export)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum AiError {
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Auth(String),
    #[error("{0}")]
    Provider(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("stopped")]
    Cancelled,
    #[error("{0}")]
    Policy(String),
    #[error("{0}")]
    Internal(String),
}

impl From<databrain_auth::AuthError> for AiError {
    fn from(e: databrain_auth::AuthError) -> Self {
        match e {
            databrain_auth::AuthError::Cancelled => AiError::Cancelled,
            other => AiError::Auth(other.to_string()),
        }
    }
}

impl From<databrain_workspace::Error> for AiError {
    fn from(e: databrain_workspace::Error) -> Self {
        AiError::Internal(e.to_string())
    }
}

impl From<databrain_query_engine::EngineError> for AiError {
    fn from(e: databrain_query_engine::EngineError) -> Self {
        AiError::Internal(e.message)
    }
}

pub type Result<T, E = AiError> = std::result::Result<T, E>;
