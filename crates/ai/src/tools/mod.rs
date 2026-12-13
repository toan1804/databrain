//! Tools the AI can call. Each tool is described by a JSON Schema (sent to
//! the model and exposed over MCP) and executed here with policy checks.

mod combined;
pub use combined::{AI_PART_ROWS_DEFAULT, AI_PART_ROWS_SETTING};
mod gate;
mod jobs;
mod notes;
pub use notes::MAX_PENDING_NOTES;
mod query;
mod running;
pub(crate) use running::RUNNING_TOOLS;
pub use running::RunningScope;
mod schema;
mod specs;
mod ui;

pub use specs::specs;

use std::sync::Arc;

use databrain_query_engine::{EventHub, QueryEngine};
use databrain_workspace::ConnectionProfile;
use serde_json::{Value, json};

use crate::policy::Rule;
use crate::types::{AiError, Result};

/// Where a tool call originated (for approvals and audit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// In-app agent: `Ask` decisions go to the approval UI.
    Agent,
    /// External MCP client: `Ask` decisions run on the client's approval
    /// where the connection accepts it, else are asked through the client.
    Mcp,
    /// In-app agent answering without the database (a connection-settings
    /// question): no tool may connect, so nothing signs in.
    AgentNoDatabase,
}

/// What to do when an MCP client can't carry DataBrain's question: a guide
/// for the agent to pass on to the user, for the connections that would
/// have to accept the client's approval (one, or each part's of a combined
/// query), each as [`connection_label`] writes it.
pub(crate) fn mcp_ask_help(connections: &[String]) -> String {
    let which = match connections {
        [one] => format!("the connection {one}"),
        many => format!("each of the connections {}", many.join(", ")),
    };
    format!(
        "Tell the user how to allow it: in DataBrain, right-click {which} → Edit connection → AI, tick \"Accept the MCP client's approval\" \
         (under \"Allow external agents (MCP)\"), save, then try again. With it on, this client's own tool approval counts and DataBrain doesn't ask again. \
         Or run it from DataBrain's assistant"
    )
}

/// `"Name"`, with ` (id …)` after it when another connection has the same
/// name (in any case), so the user can tell which one is meant.
pub(crate) fn connection_label(c: &ConnectionProfile, all: &[ConnectionProfile]) -> String {
    if all.iter().any(|o| o.id != c.id && o.name.eq_ignore_ascii_case(&c.name)) { format!("\"{}\" (id {})", c.name, c.id) } else { format!("\"{}\"", c.name) }
}

/// Tools only DataBrain's assistant has: what they do (save or run a job,
/// with load steps that write into tables) needs the user's approval in the
/// app, and an MCP client's tool approval doesn't stand in for it.
pub(crate) const APP_ONLY_TOOLS: [&str; 3] = ["create_job", "update_job", "run_job"];

/// Tools on the user's editor in the app (`specs(true)` only): an MCP
/// client has no editor of DataBrain's to read or write.
pub(crate) const EDITOR_TOOLS: [&str; 2] = ["get_editor", "write_editor"];

/// Hooks into the host for tools that need the UI.
#[async_trait::async_trait]
pub trait ToolHost: Send + Sync {
    /// Ask the user to approve an action. Returns the (possibly edited)
    /// argument value on approval, `None` on denial.
    async fn approve(&self, tool: &str, summary: &str, detail: &Value) -> Option<Value>;
    /// Whether `approve` can reach the user. The MCP server can only when the
    /// client supports elicitation (and answered so far); otherwise an Ask is
    /// refused (a connection that accepts the client's own tool approval
    /// doesn't ask at all).
    fn can_ask(&self) -> bool {
        true
    }
    /// Why `approve` can't reach the user (when `can_ask` is false), as a
    /// clause for the refusal message.
    fn cannot_ask_reason(&self) -> String {
        "this MCP client can't show DataBrain's question (it doesn't support elicitation)".into()
    }
    /// Current editor state for `get_editor`.
    async fn editor_state(&self) -> Option<Value> {
        None
    }
    /// Apply an editor change proposal (`write_editor`). Returns whether the
    /// user accepted it.
    async fn propose_edit(&self, _proposal: &Value) -> bool {
        false
    }
    /// Result currently shown in the grid.
    fn current_result(&self) -> Option<String> {
        None
    }
    /// Start a job run (`only`: those step ids). Returns the run id.
    /// Hosts without a job runner (MCP, tests) can't.
    async fn start_job(&self, _job_id: &str, _only: Option<Vec<String>>) -> std::result::Result<i64, String> {
        Err("running jobs is only available in the DataBrain app".into())
    }
    /// Cancel the running job `job_id` (a run [`Self::start_job`] began,
    /// when the user stops the assistant).
    async fn stop_job(&self, _job_id: &str) {}
}

pub struct ToolContext {
    pub engine: Arc<QueryEngine>,
    pub hub: Arc<EventHub>,
    pub profile: ConnectionProfile,
    pub session_id: Option<String>,
    pub caller: Caller,
    pub host: Arc<dyn ToolHost>,
    pub cancel: tokio_util::sync::CancellationToken,
    /// Results produced by this session (allowed for query_result).
    pub results: parking_lot::Mutex<Vec<String>>,
    /// The AI provider this conversation sends to (`None` over MCP, where the
    /// client's own model reads the answers): a connection that only allows
    /// some providers (`allowed_providers`) is closed to the others, also
    /// when it is reached from another connection's conversation.
    pub provider_id: Option<String>,
    /// The trace its calls are steps of (traces on).
    pub trace: Option<Arc<crate::trace::Tracer>>,
}

pub struct ToolOutput {
    /// Sent back to the model.
    pub content: String,
    /// Shown in the UI (structured).
    pub display: Value,
    /// What the call recorded for its trace ([`ToolContext::call`] fills it).
    pub record: CallRecord,
}

fn out(content: impl Into<String>, display: Value) -> ToolOutput {
    ToolOutput { content: content.into(), display, record: CallRecord::default() }
}

/// What one tool call recorded for its trace: the rules that decided it,
/// in the order they applied (a re-review after an edit, each part of a
/// combined query), and the audit rows it wrote. A record only: nothing
/// reads it to decide.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallRecord {
    pub rules: Vec<Rule>,
    pub audit_ids: Vec<i64>,
    /// The audit's decision words, in order (`allowed`, `approved`…).
    pub decisions: Vec<String>,
    /// How it was approved (gate): the card's kind and question, when it
    /// was asked and answered, by whom, and the SQL if edited.
    pub approval: Option<Value>,
    /// What went back to the model of each result (rows, rows sent,
    /// masked column names): never a value.
    pub results: Vec<Value>,
    /// The query time limit it ran under.
    pub time_limit_secs: Option<u64>,
    /// Its trace step (begun before it ran), for the queries it runs.
    pub step: Option<i64>,
}

tokio::task_local! {
    /// The record of the tool call this task is running ([`ToolContext::call`]).
    /// Task-local, not on the context: Kiro's calls share one context and
    /// may run at once.
    static RECORD: std::cell::RefCell<CallRecord>;
}

/// Record the rule that decided this step of the current tool call (no-op
/// outside one).
pub(crate) fn note_rule(rule: Rule) {
    let _ = RECORD.try_with(|r| r.borrow_mut().rules.push(rule));
}

/// Run `f` without recording into the current call: a check used only to
/// filter what is shown, or repeated for the audit.
pub(crate) fn unrecorded<T>(f: impl FnOnce() -> T) -> T {
    RECORD.sync_scope(Default::default(), f)
}

/// A table access refusal as the call's error, its rule recorded.
pub(crate) fn refused(r: crate::access::Refusal) -> AiError {
    note_rule(r.rule);
    AiError::Policy(r.reason)
}

pub(crate) fn note_audit(id: i64) {
    let _ = RECORD.try_with(|r| r.borrow_mut().audit_ids.push(id));
}

/// Run `f` as a tool call whose step is `step`: what it records, with its result.
/// For tools that don't go through [`ToolContext::call`] (MCP's running queries).
pub(crate) fn with_record<T>(step: Option<i64>, f: impl FnOnce() -> T) -> (T, CallRecord) {
    RECORD.sync_scope(std::cell::RefCell::new(CallRecord { step, ..Default::default() }), || {
        let out = f();
        (out, RECORD.with(|r| r.take()))
    })
}

/// Change the current tool call's record (no-op outside one).
pub(crate) fn note(f: impl FnOnce(&mut CallRecord)) {
    let _ = RECORD.try_with(|r| f(&mut r.borrow_mut()));
}

/// The current tool call's trace step, for the queries it runs (their
/// history rows name it).
pub(crate) fn current_step() -> Option<i64> {
    RECORD.try_with(|r| r.borrow().step).ok().flatten()
}

fn arg<'a>(args: &'a Value, k: &str) -> Result<&'a str> {
    args.get(k).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).ok_or_else(|| AiError::Policy(format!("missing argument `{k}`")))
}

impl ToolContext {
    /// Record a tool call in the audit log, on this conversation's
    /// connection ([`Self::audit_on`] for another).
    fn audit(&self, tool: &str, args: &Value, decision: &str, summary: Option<&str>) {
        self.audit_on(&self.profile.id, tool, args, decision, summary);
    }

    /// Record a tool call in the audit log on `connection`, the one it
    /// used. Always given by the code, never read from the call's arguments
    /// (the model writes those).
    fn audit_on(&self, connection: &str, tool: &str, args: &Value, decision: &str, summary: Option<&str>) {
        tracing::info!(tool, decision, caller = ?self.caller, connection = %connection, "AI tool call");
        if let Ok(id) = self.engine.workspace().add_audit(self.session_id.as_deref(), Some(connection), tool, args, decision, summary) {
            note_audit(id);
        }
        note(|r| r.decisions.push(decision.to_string()));
    }

    /// The connection tool `name` works on with `args`, for the audit of a
    /// refusal or an error: another connection only for the tools that take
    /// `connection` (when it resolves), Results for SQL over outputs.
    fn connection_used(&self, name: &str, args: &Value) -> String {
        let results = || self.engine.results_connection().map(|p| p.id).unwrap_or_else(|_| self.profile.id.clone());
        match name {
            "query_outputs" => results(),
            "search_schema" | "describe_table" | "find_join_path" | "index_tables" | "list_tables" | "run_query" => {
                // Resolved again for the audit only: its rules are already in the record.
                let Ok(target) = unrecorded(|| self.schema_target(args)) else { return self.profile.id.clone() };
                // SQL naming outputs on a connection other than DuckDB runs on Results (`run_query`).
                let sql = args.get("sql").and_then(Value::as_str).unwrap_or("");
                if name == "run_query"
                    && target.config.kind != databrain_connector_core::ConnectorKind::Duckdb
                    && !self.engine.outputs().referenced(sql).is_empty()
                {
                    return results();
                }
                target.id
            }
            _ => self.profile.id.clone(),
        }
    }

    /// Execute one tool call. Errors are returned to the model as text.
    pub async fn call(&self, name: &str, args: &Value) -> ToolOutput {
        // Its step is begun before it runs: the queries it runs name it.
        let begun = crate::trace::now_ms();
        let t0 = std::time::Instant::now();
        let step = self.trace.as_ref().and_then(|t| {
            t.add(databrain_workspace::NewAiStep {
                kind: "tool".into(),
                started_at: begun,
                tool: Some(name.into()),
                data: json!({"args": args}),
                ..Default::default()
            })
        });
        let o = RECORD
            .scope(std::cell::RefCell::new(CallRecord { step, ..Default::default() }), async {
                let mut o = self.call_unrecorded(name, args).await;
                o.record = RECORD.with(|r| r.take());
                o
            })
            .await;
        if let (Some(t), Some(id)) = (&self.trace, step) {
            let on = self.connection_used(name, args);
            t.finish(id, &crate::trace::tool_step(begun, t0.elapsed().as_millis() as u64, name, &on, args, &o.record, &o.content));
        }
        o
    }

    /// [`Self::call`], recording into the call's record.
    async fn call_unrecorded(&self, name: &str, args: &Value) -> ToolOutput {
        if self.caller == Caller::AgentNoDatabase {
            return out("ERROR: tools are off for this question (it is about connection settings, not data): answer from the text you were given", Value::Null);
        }
        if self.caller == Caller::Mcp && APP_ONLY_TOOLS.contains(&name) {
            let e = format!("{name} is only available in DataBrain's assistant, not over MCP: jobs are created, changed and run there");
            note_rule(Rule::AppOnlyTool);
            self.audit(name, args, "blocked", Some(&e));
            return out(format!("ERROR: {e}"), json!({"error": e}));
        }
        if self.caller == Caller::Mcp && EDITOR_TOOLS.contains(&name) {
            let e = format!("{name} works on the editor of DataBrain's assistant and is not available over MCP");
            note_rule(Rule::EditorTool);
            self.audit(name, args, "blocked", Some(&e));
            return out(format!("ERROR: {e}"), json!({"error": e}));
        }
        // Arguments that aren't a JSON object (cut off mid-stream: the
        // provider's text is kept as `_raw`): nothing is guessed from them.
        let malformed = match args {
            Value::Object(m) => m.len() == 1 && m.contains_key("_raw"),
            Value::Null => false,
            _ => true,
        };
        let r = if malformed {
            note_rule(Rule::Malformed);
            let raw = args.get("_raw").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| args.to_string());
            Err(AiError::Provider(format!(
                "the arguments of {name} are not a complete JSON object (cut off?): {}; call it again with complete arguments",
                trunc(&raw, 200)
            )))
        } else {
            self.dispatch(name, args).await
        };
        match r {
            Ok(o) => o,
            Err(e) => {
                let decision = if matches!(e, AiError::Policy(_)) { "blocked" } else { "error" };
                self.audit_on(&self.connection_used(name, args), name, args, decision, Some(&e.to_string()));
                out(format!("ERROR: {e}"), json!({"error": e.to_string()}))
            }
        }
    }

    /// The tool `name` itself.
    async fn dispatch(&self, name: &str, args: &Value) -> Result<ToolOutput> {
        match name {
            "search_schema" => self.search_schema(args),
            "describe_table" => self.describe_table(args).await,
            "find_join_path" => self.find_join_path(args),
            "index_tables" => self.index_tables(args).await,
            "list_tables" => self.list_tables(args),
            "get_sample_rows" => self.sample_rows(args).await,
            "run_query" => self.run_query(args).await,
            "query_result" => self.query_result(args).await,
            "result_summary" => self.result_summary(args),
            "list_outputs" => self.list_outputs(args),
            "query_outputs" => self.query_outputs(args).await,
            "add_knowledge_note" => self.add_note(args).await,
            "update_knowledge_note" => self.update_note(args).await,
            "add_knowledge_join" => self.add_join(args),
            "list_knowledge_notes" => self.list_notes(args),
            "save_query" => self.save_query(args).await,
            "list_connections" => self.list_connections(),
            "list_running_queries" => Ok(self.running_scope().list()),
            "stop_query" => Ok(self.running_scope().stop(args)),
            "list_jobs" => self.list_jobs(args),
            "get_job" => self.get_job(args),
            "create_job" => self.create_job(args).await,
            "update_job" => self.update_job(args).await,
            "run_job" => self.run_job(args).await,
            "get_editor" => match self.host.editor_state().await {
                Some(v) => self.editor_allowed(&v).map(|()| out(v.to_string(), v)),
                None => Err(AiError::Policy("no editor available".into())),
            },
            "write_editor" => self.write_editor(args).await,
            other => Err(AiError::Policy(format!("unknown tool `{other}`"))),
        }
    }

    /// `get_editor`'s answer may go to this conversation's provider: no
    /// combined statement in its text has a part on a connection that
    /// doesn't allow it (the UI leaves such text out; this checks what came).
    fn editor_allowed(&self, v: &Value) -> Result<()> {
        let texts: Vec<&str> = ["sql", "selection", "failed_sql"].iter().filter_map(|k| v.get(*k).and_then(Value::as_str)).collect();
        if texts.iter().all(|t| !t.contains('@')) {
            return Ok(());
        }
        let all = self.engine.workspace().list_connections()?;
        match texts.iter().find_map(|t| crate::combined_text::refusal(&all, t, self.profile.config.kind, self.provider_id.as_deref())) {
            Some(why) => Err(AiError::Policy(format!("the editor can't be read here: {why}"))),
            None => Ok(()),
        }
    }

    /// `p`'s schema and data may go to this conversation's provider.
    pub(crate) fn provider_allowed(&self, p: &ConnectionProfile) -> Result<()> {
        if crate::policy::provider_allowed(&p.ai_policy, self.provider_id.as_deref()) {
            return Ok(());
        }
        note_rule(Rule::ProviderNotAllowed { connection_id: p.id.clone() });
        Err(AiError::Policy(format!(
            "\"{}\" doesn't allow this conversation's AI provider (Connection → AI settings → allowed providers); its tables and data can't be used here",
            p.name
        )))
    }

    /// Connection a schema tool looks at: `connection` (name or id) or the current one.
    fn schema_target(&self, args: &Value) -> Result<ConnectionProfile> {
        let Some(want) = args.get("connection").and_then(|c| c.as_str()).map(str::trim).filter(|c| !c.is_empty()) else {
            return Ok(self.profile.clone());
        };
        if want == self.profile.id || want.eq_ignore_ascii_case(&self.profile.name) {
            return Ok(self.profile.clone());
        }
        let refs = self.conn_refs()?;
        let c = crate::jobs::resolve_conn(&refs, want)?;
        let p = self.engine.workspace().get_connection(&c.id)?;
        note_rule(Rule::OtherConnection { connection_id: p.id.clone() });
        // MCP hosts only see connections shared with them.
        if self.caller == Caller::Mcp && !p.ai_policy.mcp_enabled && !c.results {
            note_rule(Rule::McpNotShared { connection_id: p.id.clone() });
            return Err(AiError::Policy(format!("\"{}\" is not shared with MCP", p.name)));
        }
        self.provider_allowed(&p)?;
        Ok(p)
    }

    /// Connections for jobs: every saved one, plus the Results (DuckDB) connection.
    fn conn_refs(&self) -> Result<Vec<crate::jobs::ConnRef>> {
        let results = self.engine.results_connection().ok().map(|p| p.id);
        Ok(self
            .engine
            .workspace()
            .list_connections()?
            .into_iter()
            .map(|p| crate::jobs::ConnRef {
                results: results.as_deref() == Some(p.id.as_str()),
                ai_enabled: p.ai_policy.ai_enabled || results.as_deref() == Some(p.id.as_str()),
                read_only: p.config.read_only,
                kind: p.config.kind,
                name: p.name,
                id: p.id,
            })
            .collect())
    }

    fn list_connections(&self) -> Result<ToolOutput> {
        let ws = self.engine.workspace();
        let results = self.engine.results_connection().ok().map(|p| p.id);
        let mut text = String::new();
        let mut shown = Vec::new();
        let connected = self.engine.connected_ids();
        for p in ws.list_connections()? {
            let is_results = results.as_deref() == Some(p.id.as_str());
            if !p.ai_policy.ai_enabled && !is_results {
                continue;
            }
            let env = serde_json::to_value(p.env).ok().and_then(|v| v.as_str().map(str::to_string)).filter(|e| e != "none");
            let indexed = crate::catalog::AiTables::with_profile(ws, &p).count().unwrap_or(0);
            text.push_str(&format!(
                "- \"{}\" · {}{}{}{}{}{}\n",
                p.name,
                p.config.kind.dialect_name(),
                env.as_deref().map(|e| format!(" · {e}")).unwrap_or_default(),
                if p.config.read_only { " · read-only" } else { "" },
                if connected.contains(&p.id) { " · connected" } else { "" },
                if p.id == self.profile.id { " · current" } else { "" },
                if is_results {
                    " · Results: DuckDB over outputs (results.<name>), use it to combine connections in a job".to_string()
                } else {
                    format!(" · {indexed} tables indexed")
                },
            ));
            shown.push(json!({"id": p.id, "name": p.name, "kind": p.config.kind}));
        }
        self.audit("list_connections", &json!({}), "allowed", Some(&format!("{} connections", shown.len())));
        Ok(out(text, json!({"connections": shown})))
    }
}

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() > n { s.chars().take(n).collect::<String>() + "…" } else { s.to_string() }
}
