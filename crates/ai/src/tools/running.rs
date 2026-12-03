//! `list_running_queries` and `stop_query`: the queries running now, as
//! the assistant may know of them, and stopping the ones an assistant
//! started (docs/design/running-queries.md §7). They take no connection:
//! each run is checked on its own connection's rules.

use std::sync::Arc;

use databrain_query_engine::{EngineError, EventHub, QueryEngine, STOPPED, StatementOutcomeView, TimeLimit};
use databrain_workspace::{ConnectionProfile, RunPlace, RunningQuery, now_ms};
use serde_json::{Value, json};

use super::{Caller, ToolContext, ToolHost, ToolOutput, arg, out};
use crate::types::AiError;

/// The tools that work on every connection at once (over MCP: no
/// `connection` argument).
pub(crate) const RUNNING_TOOLS: [&str; 2] = ["list_running_queries", "stop_query"];

/// Why a statement the assistant ran was stopped with: what the model must
/// not do next.
pub(crate) const STOPPED_BY_ASSISTANT: &str = "Stopped by the assistant";

/// SQL of a running query shown to the assistant, at most (characters).
const SQL_SHOWN: usize = 300;

/// What the model is told after a statement stopped for a reason (from
/// DataBrain's History, or by an assistant): not to run it again.
pub(crate) fn stopped_note(e: &EngineError) -> &'static str {
    if e.code.as_deref() == Some(STOPPED) { " Don't run it again unless the user asks." } else { "" }
}

/// Why a query the assistant or an MCP client ran was stopped at its time
/// limit (`after`): what the model can do next.
pub(crate) fn time_limit_reason(after: std::time::Duration) -> String {
    format!(
        "Stopped after {} (the query time limit for the assistant and MCP clients, set in DataBrain's Settings > Queries). \
         Try a narrower query (filter, LIMIT) or ask the user to raise the limit.",
        duration_text(after)
    )
}

/// A time limit as said: "10 min", "1 h 30 min", "45 s", "200 ms".
fn duration_text(d: std::time::Duration) -> String {
    let ms = d.as_millis();
    let s = d.as_secs();
    match () {
        _ if ms < 1000 => format!("{ms} ms"),
        _ if s < 60 || (s < 600 && !s.is_multiple_of(60)) => format!("{s} s"),
        _ if s < 3600 => format!("{} min", s / 60),
        _ if s % 3600 / 60 == 0 => format!("{} h", s / 3600),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// Whether statement error `e` is the stop at `limit` (the engine's stop,
/// code [`STOPPED`], with the limit's own reason).
pub(super) fn is_limit_stop(e: &EngineError, limit: &TimeLimit) -> bool {
    e.code.as_deref() == Some(STOPPED) && e.message == limit.reason
}

/// The limit a run waited on within was stopped at, if it was.
pub(super) fn over_limit<'a>(limit: Option<&'a TimeLimit>, outcomes: &[StatementOutcomeView]) -> Option<&'a TimeLimit> {
    limit.filter(|l| outcomes.iter().any(|o| o.error.as_ref().is_some_and(|e| is_limit_stop(e, l))))
}

/// The tool's answer for a run stopped at `limit`: an error (over MCP, the
/// client's tool error), with what the statements before it returned.
pub(super) fn limit_error(limit: &TimeLimit, before: &str) -> AiError {
    let before = before.trim_end();
    AiError::Internal(if before.is_empty() { limit.reason.clone() } else { format!("{}\nBefore it stopped:\n{before}", limit.reason) })
}

/// How long it has run: "12 s", "3 min", "1 h 5 min".
fn elapsed(ms: i64) -> String {
    let s = (ms / 1000).max(0);
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// Who asks: the chat in the app, or the MCP server.
pub struct RunningScope {
    pub engine: Arc<QueryEngine>,
    pub hub: Arc<EventHub>,
    pub caller: Caller,
    pub session_id: Option<String>,
    pub provider_id: Option<String>,
    pub host: Arc<dyn ToolHost>,
    pub cancel: tokio_util::sync::CancellationToken,
}

impl RunningScope {
    /// A tool context on `profile`, for its checks.
    fn on(&self, profile: ConnectionProfile) -> ToolContext {
        ToolContext {
            engine: self.engine.clone(),
            hub: self.hub.clone(),
            profile,
            session_id: self.session_id.clone(),
            caller: self.caller,
            host: self.host.clone(),
            cancel: self.cancel.clone(),
            results: parking_lot::Mutex::new(vec![]),
            provider_id: self.provider_id.clone(),
            trace: None,
        }
    }

    /// Whether this caller may know of work on `p`: the AI on, shared with
    /// MCP over MCP (Results always is: MCP's `query_outputs` runs there,
    /// each output checked on its own connection), allowing the chat's provider.
    fn may_use(&self, p: &ConnectionProfile) -> bool {
        let results = p.config.kind == databrain_connector_core::ConnectorKind::Duckdb && p.config.opt(databrain_query_engine::RESULTS_MARKER) == Some("1");
        p.ai_policy.ai_enabled
            && (self.caller != Caller::Mcp || p.ai_policy.mcp_enabled || results)
            && crate::policy::provider_allowed(&p.ai_policy, self.provider_id.as_deref())
    }

    /// The running queries this caller may know of, with their connections.
    fn visible(&self) -> Vec<(RunningQuery, ConnectionProfile)> {
        let conns = self.engine.workspace().list_connections().unwrap_or_default();
        self.engine
            .running_everywhere()
            .into_iter()
            .filter_map(|r| conns.iter().find(|c| c.id == r.connection_id).filter(|c| self.may_use(c)).cloned().map(|c| (r, c)))
            .collect()
    }

    /// Whether `stop_query` stops `r`: an assistant's, running in this process.
    fn stoppable(&self, r: &RunningQuery) -> bool {
        matches!(r.place, RunPlace::Assistant { .. } | RunPlace::Mcp) && r.owner == self.engine.owner() && self.engine.is_running(&r.id)
    }

    /// `r`'s SQL as the assistant may read it, or why not: only an
    /// assistant's, whole (not cut), under the checks the assistant's
    /// outputs pass (table rules, the results it reads, a combined
    /// statement's parts).
    fn shared_sql(&self, r: &RunningQuery, p: &ConnectionProfile) -> std::result::Result<String, &'static str> {
        if !matches!(r.place, RunPlace::Assistant { .. } | RunPlace::Mcp) {
            return Err("not shared: started by the user, a job or a terminal");
        }
        if r.sql_cut {
            return Err("not shared: too long to check");
        }
        if crate::access::check_sql(p, &r.sql).is_err() {
            return Err("not shared: it reads tables the assistant may not read");
        }
        if p.config.kind == databrain_connector_core::ConnectorKind::Duckdb
            && super::unrecorded(|| self.on(p.clone()).check_sql_inputs(&r.sql, None, 1, "This query")).is_err()
        {
            return Err("not shared: it reads results the assistant may not read");
        }
        if r.sql.contains('@') {
            let all = self.engine.workspace().list_connections().unwrap_or_default();
            if crate::combined_text::refusal_for(&all, &r.sql, p.config.kind, self.provider_id.as_deref(), self.caller == Caller::Mcp).is_some() {
                return Err("not shared: a part's connection doesn't allow the assistant");
            }
        }
        Ok(r.sql.chars().take(SQL_SHOWN).collect())
    }

    /// Where it runs, without names the assistant may not have.
    fn place(&self, r: &RunningQuery) -> String {
        match &r.place {
            RunPlace::Tab { .. } => "a query tab".into(),
            RunPlace::Notebook { .. } => "a notebook cell".into(),
            RunPlace::Dashboard { .. } => "a dashboard chart".into(),
            RunPlace::Explorer { .. } => "the table explorer".into(),
            RunPlace::Assistant { chat } if Some(chat) == self.session_id.as_ref() => "this chat".into(),
            RunPlace::Assistant { .. } => "another assistant chat".into(),
            RunPlace::Mcp if self.caller == Caller::Mcp => "an MCP client".into(),
            RunPlace::Mcp => "an MCP client (another process)".into(),
            RunPlace::Terminal => "a terminal (dbr)".into(),
            RunPlace::JobStep { .. } => "a job step".into(),
            RunPlace::Other => "DataBrain".into(),
        }
    }

    fn audit(&self, connection: Option<&str>, tool: &str, args: &Value, decision: &str, summary: &str) {
        tracing::info!(tool, decision, caller = ?self.caller, "AI tool call");
        if let Ok(id) = self.engine.workspace().add_audit(self.session_id.as_deref(), connection, tool, args, decision, Some(summary)) {
            super::note_audit(id);
        }
    }

    /// `list_running_queries`.
    pub fn list(&self) -> ToolOutput {
        let now = now_ms();
        let runs = self.visible();
        if runs.is_empty() {
            return out("No queries are running on the connections the assistant may use.", json!({"running": []}));
        }
        let mut text = format!("Running now ({}):\n", runs.len());
        let mut shown = Vec::new();
        for (r, p) in &runs {
            let stoppable = self.stoppable(r);
            let sql = self.shared_sql(r, p);
            text.push_str(&format!(
                "- id {}: {} on \"{}\", running {}{}{}. ",
                r.id,
                self.place(r),
                p.name,
                elapsed(now - r.started_at),
                if r.statements > 1 { format!(", statement {} of {}", r.statement, r.statements) } else { String::new() },
                if r.stopping { ", stopping" } else { "" },
            ));
            text.push_str(if stoppable { "You can stop it (stop_query)." } else { "Not yours to stop." });
            match &sql {
                Ok(s) => text.push_str(&format!(" SQL: {s}\n")),
                Err(why) => text.push_str(&format!(" (SQL {why})\n")),
            }
            shown.push(json!({
                "id": r.id,
                "place": self.place(r),
                "origin": r.origin,
                "connection": p.name,
                "elapsed_ms": now - r.started_at,
                "statement": r.statement,
                "statements": r.statements,
                "stoppable": stoppable,
                "sql": sql.ok(),
            }));
        }
        self.audit(None, "list_running_queries", &json!({}), "allowed", &format!("{} running", runs.len()));
        out(text, json!({"running": shown}))
    }

    /// `stop_query {id}`.
    pub fn stop(&self, args: &Value) -> ToolOutput {
        let refuse = |conn: Option<&str>, why: String| {
            self.audit(conn, "stop_query", args, "blocked", &why);
            out(format!("ERROR: {why}"), json!({"error": why}))
        };
        let id = match arg(args, "id") {
            Ok(id) => id.to_string(),
            Err(e) => return refuse(None, e.to_string()),
        };
        // Only what the list shows it: a run it may not know of is "not running".
        let Some((r, p)) = self.visible().into_iter().find(|(r, _)| r.id == id) else {
            return refuse(None, format!("No query with id {id} is running (list_running_queries lists them)"));
        };
        if matches!(r.place, RunPlace::JobStep { .. }) {
            return refuse(Some(&p.id), "That query is a job step's: stop the job in DataBrain (the job then records why the step stopped)".into());
        }
        if !self.stoppable(&r) {
            return refuse(Some(&p.id), "That query wasn't started by the assistant here: stop it in DataBrain (History → Running now)".into());
        }
        if !self.engine.cancel_with(&id, databrain_query_engine::StopBy::Assistant, STOPPED_BY_ASSISTANT) {
            return refuse(Some(&p.id), format!("Query {id} has just ended"));
        }
        let first = r.sql.lines().next().unwrap_or("").chars().take(120).collect::<String>();
        self.audit(Some(&p.id), "stop_query", &json!({"id": id}), "stopped", &first);
        out(format!("Stopped query {id} on \"{}\".", p.name), json!({"stopped": id}))
    }
}

impl ToolContext {
    /// The time limit of a query this caller runs (the assistant's or an MCP
    /// client's: one setting), read for each run so the MCP server follows
    /// a change made in the app. `None`: no limit.
    pub(super) fn time_limit(&self) -> Option<TimeLimit> {
        let after = self.engine.workspace().ai_query_time_limit()?;
        super::note(|r| r.time_limit_secs = Some(after.as_secs()));
        Some(TimeLimit { after, reason: time_limit_reason(after) })
    }

    /// The scope of `list_running_queries` and `stop_query` for this chat.
    pub(super) fn running_scope(&self) -> RunningScope {
        RunningScope {
            engine: self.engine.clone(),
            hub: self.hub.clone(),
            caller: self.caller,
            session_id: self.session_id.clone(),
            provider_id: self.provider_id.clone(),
            host: self.host.clone(),
            cancel: self.cancel.clone(),
        }
    }

    /// A run on `part`'s session refused or failed: over MCP, a busy session
    /// (its earlier query still running, left by a client that gave up on
    /// it) says which query and how to stop it.
    pub(super) fn run_error(&self, e: EngineError, part: databrain_workspace::AiPart) -> AiError {
        if e.kind != "busy" || self.caller != Caller::Mcp {
            return e.into();
        }
        let key = databrain_workspace::SessionRole::Ai { chat: "mcp".into(), part }.key();
        let Some(r) = self.engine.running().into_iter().find(|r| r.run_key == key) else { return e.into() };
        let conn = self.engine.workspace().get_connection(&r.connection_id).map(|c| c.name).unwrap_or_else(|_| r.connection_id.clone());
        AiError::Policy(format!(
            "Your earlier query on \"{conn}\" (running {}) is still running: wait for it, or stop it with stop_query {{\"id\": \"{}\"}}",
            elapsed(now_ms() - r.started_at),
            r.id
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_time_limit_is_said_in_the_unit_it_was_set_in() {
        let said = |ms: u64| duration_text(Duration::from_millis(ms));
        assert_eq!(said(200), "200 ms");
        assert_eq!(said(45_000), "45 s");
        assert_eq!(said(90_000), "90 s");
        assert_eq!(said(600_000), "10 min");
        assert_eq!(said(3_600_000), "1 h");
        assert_eq!(said(5_400_000), "1 h 30 min");
        assert_eq!(said(86_400_000), "24 h");
        let r = time_limit_reason(Duration::from_secs(600));
        assert!(r.starts_with("Stopped after 10 min (") && r.contains("Settings > Queries") && r.contains("LIMIT"), "{r}");
    }
}
