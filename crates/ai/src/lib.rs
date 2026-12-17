//! DataBrain AI mode: LLM providers, database knowledge, tools with a policy
//! engine, and the agent loop.

pub mod access;
pub mod agent;
pub mod bot;
pub mod brief;
pub mod catalog;
pub mod combined_text;
pub mod ghost;
pub mod jobs;
pub mod kiro;
pub mod knowledge;
pub mod learn;
pub mod mcp;
pub mod meter;
pub mod pii;
pub mod policy;
pub mod providers;
pub mod resultsql;
pub mod sse;
pub mod testdata;
pub mod tools;
pub mod trace;
pub mod types;

pub use agent::{Agent, AgentEvent, AgentRequest, AgentSink, Mode, UiContext, provider_for};
pub use providers::{LlmProvider, ProviderAuth, ProviderConfig, ProviderKind};
pub use tools::{Caller, ToolContext, ToolHost};
pub use types::*;
