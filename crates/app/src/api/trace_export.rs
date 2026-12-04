//! "Export trace…" (docs/design/ai-and-query-trace.md §5.5): one JSON file
//! with a conversation's, a turn's, an MCP client's or a run's trace and
//! the query traces it links to. By default the SQL and the error and
//! notice texts are left out (each replaced by its length and kind); with
//! `include_text` they are kept, redacted again. Connections by name and
//! kind only.

use std::collections::BTreeMap;

use databrain_workspace::{AiTrace, AiTraceStep, HistoryEntry, Workspace};
use serde::Deserialize;
use serde_json::{Value, json};

use super::AppState;
use databrain_query_engine::{EngineError, Result};

/// What to export.
#[derive(Debug, Clone, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceExportOf {
    /// Every turn of a conversation.
    Conversation { session_id: String },
    /// One turn, or an MCP client's trace.
    Trace { trace_id: String },
    /// One statement (a History entry).
    Run {
        #[ts(as = "f64")]
        history_id: i64,
    },
}

/// A text's shape, when its text is left out: its length, and its kind
/// (a statement's first keyword) or code (an error's, as `ORA-00942`).
fn shape(text: &str, sql: bool) -> Value {
    let mut v = json!({"chars": text.chars().count()});
    if sql {
        v["kind"] = json!(databrain_connector_core::sql::leading_keyword(text).to_ascii_lowercase());
    } else if let Some(code) = error_code(text) {
        v["code"] = json!(code);
    }
    v
}

/// The error code `text` starts its message with, in the forms databases
/// give it: `ORA-00942` (and Oracle's `PLS-`, `TNS-`, `DPI-`, `NJS-`),
/// `SQLSTATE 42P01`, `Code: 60`, `ERROR 1146`, `Msg 208`. Only these:
/// another `ABC-123` in an error is often a value (`Key (sku)=(ABC-12345)`).
fn error_code(text: &str) -> Option<String> {
    const PREFIXES: [&str; 5] = ["ORA-", "PLS-", "TNS-", "DPI-", "NJS-"];
    for w in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | ':')) {
        if let Some(p) = PREFIXES.iter().find(|p| w.starts_with(**p)) {
            let digits = &w[p.len()..];
            if (4..=5).contains(&digits.len()) && digits.chars().all(|c| c.is_ascii_digit()) {
                return Some(w.to_string());
            }
        }
    }
    let lower = text.to_ascii_lowercase();
    for (key, alnum) in [("sqlstate ", true), ("code: ", false), ("error ", false), ("msg ", false)] {
        let Some(i) = lower.find(key) else { continue };
        let code: String = text[i + key.len()..].chars().take_while(|c| if alnum { c.is_ascii_alphanumeric() } else { c.is_ascii_digit() }).collect();
        // SQLSTATE: five characters; the others: a number.
        if (alnum && code.len() == 5) || (!alnum && (1..=6).contains(&code.len())) {
            return Some(format!("{}{code}", &text[i..i + key.len()]));
        }
    }
    None
}

/// `s` without passwords and keys (as History and the audit redact, and
/// the trace's key shapes).
fn redact_str(s: &str) -> String {
    databrain_ai::trace::scrub_keys(&databrain_connector_core::sql::redact_text(s))
}

/// Every string in `v` redacted again.
fn redact(v: &Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::String(s) => *s = redact_str(s),
            Value::Array(a) => a.iter_mut().for_each(walk),
            Value::Object(m) => m.values_mut().for_each(walk),
            _ => {}
        }
    }
    let mut v = databrain_workspace::redact_json(v);
    walk(&mut v);
    v
}

/// Parts of a step's data kept whole without the text: numbers, DataBrain's
/// words and codes, the provider's report (model, request id, tokens), the
/// shape of each result (rows, masked column names), table names the
/// knowledge gave.
const KEPT_TREES: [&str; 6] = ["report", "results", "decisions", "audit_ids", "connections", "knowledge"];
/// Strings kept without the text: DataBrain's own words.
const KEPT_WORDS: [&str; 7] = ["provider_kind", "outcome", "stop_reason", "by", "status", "mode", "kind"];
/// Strings that are SQL: their shape says the statement's kind.
const SQL_KEYS: [&str; 6] = ["sql", "proposed_sql", "approved_sql", "before_sql", "after_sql", "query"];

/// A step's data; unless `text`, every string not known to be DataBrain's
/// own word is replaced by its shape (SQL, errors, the question, any tool
/// argument at any depth, what a new field may hold).
fn step_data(mut d: Value, text: bool) -> Value {
    if text {
        return redact(&d);
    }
    fn hide(v: &mut Value, key: &str) {
        if KEPT_TREES.contains(&key) {
            return;
        }
        match v {
            Value::String(s) if !KEPT_WORDS.contains(&key) => *v = shape(s, SQL_KEYS.contains(&key)),
            Value::Array(a) => a.iter_mut().for_each(|x| hide(x, key)),
            Value::Object(m) => m.iter_mut().for_each(|(k, x)| hide(x, k)),
            _ => {}
        }
    }
    hide(&mut d, "");
    d
}

fn step(s: &AiTraceStep, text: bool) -> Value {
    json!({
        "seq": s.seq,
        "kind": s.kind,
        "started_at": s.started_at,
        "duration_ms": s.duration_ms,
        // Kiro's own tools are named by Kiro's title for the call ("Reading notes.txt").
        "tool": match (&s.tool, s.kind.as_str(), text) {
            (Some(t), "agent_tool", false) => shape(t, false),
            (t, _, _) => json!(t),
        },
        "connection_id": s.connection_id,
        "decision": s.decision,
        "rule": s.rule,
        "audit_id": s.audit_id,
        "data": step_data(s.data.clone(), text),
    })
}

fn query(ws: &Workspace, h: &HistoryEntry, step: Option<i64>, text: bool) -> Value {
    let trace = ws.history_trace(h.id).ok().flatten().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let (sql, error) = if text {
        (json!(redact_str(&h.sql)), json!(h.error.as_deref().map(redact_str)))
    } else {
        (shape(&h.sql, true), json!(h.error.as_deref().map(|e| shape(e, false))))
    };
    json!({
        "history_id": h.id,
        "step_id": step,
        "connection_id": h.connection_id,
        "origin": h.origin,
        "started_at": h.started_at,
        "duration_ms": h.duration_ms,
        "rows": h.rows,
        "status": h.status,
        "group_id": h.group_id,
        "sql": sql,
        "error": error,
        "trace": trace,
    })
}

/// A connection's name without where it is: a name DataBrain gave it is
/// `database@host` (or the account, the project, the file's name).
fn name_without_address(name: &str, c: &databrain_connector_core::ConnectionConfig) -> String {
    let mut out = name.to_string();
    let file = c.file_path.as_deref().and_then(|p| std::path::Path::new(p).file_name()).and_then(|f| f.to_str());
    let places = [c.host.as_deref(), c.options.get("account").map(String::as_str), c.options.get("project").map(String::as_str), c.file_path.as_deref(), file];
    for p in places.into_iter().flatten().filter(|p| p.len() >= 2) {
        // ASCII lowercasing keeps byte offsets.
        while let Some(i) = out.to_ascii_lowercase().find(&p.to_ascii_lowercase()) {
            out.replace_range(i..i + p.len(), "…");
        }
    }
    out
}

/// Every step of trace `id`, oldest first.
fn all_steps(ws: &Workspace, id: &str) -> Result<Vec<AiTraceStep>> {
    let mut out: Vec<AiTraceStep> = Vec::new();
    let mut before = None;
    loop {
        let page = ws.ai_trace_steps(id, before, databrain_workspace::ai_trace::STEPS_PAGE)?;
        let Some(first) = page.first() else { break };
        before = Some(first.seq);
        let done = first.seq <= 1 || page.len() < databrain_workspace::ai_trace::STEPS_PAGE as usize;
        out.splice(0..0, page);
        if done {
            break;
        }
    }
    Ok(out)
}

/// The export as JSON (written to `path` by [`export_trace`]).
pub fn trace_export(state: &AppState, of: &TraceExportOf, include_text: bool) -> Result<Value> {
    let ws = &state.workspace;
    let traces: Vec<AiTrace> = match of {
        TraceExportOf::Conversation { session_id } => ws.ai_traces_of_session(session_id)?,
        TraceExportOf::Trace { trace_id } => ws.ai_trace(trace_id)?.into_iter().collect(),
        TraceExportOf::Run { .. } => vec![],
    };
    let mut connections: BTreeMap<String, Value> = BTreeMap::new();
    let all = ws.list_connections()?;
    let mut name = |id: &Option<String>| {
        if let Some(id) = id
            && let Some(c) = all.iter().find(|c| &c.id == id)
        {
            connections.entry(id.clone()).or_insert_with(
                || json!({"id": c.id, "name": if include_text { c.name.clone() } else { name_without_address(&c.name, &c.config) }, "kind": c.config.kind}),
            );
        }
    };
    let mut out_traces = Vec::new();
    let mut queries = Vec::new();
    for t in &traces {
        name(&t.connection_id);
        let steps = all_steps(ws, &t.id)?;
        for s in &steps {
            name(&s.connection_id);
            if s.kind == "tool" {
                for h in ws.history_of_ai_step(s.id)? {
                    name(&h.connection_id);
                    queries.push(query(ws, &h, Some(s.id), include_text));
                }
            }
        }
        out_traces.push(json!({
            "id": t.id,
            "caller": t.caller,
            "client": t.client,
            "provider_kind": t.provider_kind,
            "model": t.model,
            "connection_id": t.connection_id,
            "started_at": t.started_at,
            "ended_at": t.ended_at,
            "status": t.status,
            "end_reason": t.end_reason.as_deref().map(|r| if include_text { json!(redact_str(r)) } else { shape(r, false) }),
            "steps": steps.iter().map(|s| step(s, include_text)).collect::<Vec<_>>(),
        }));
    }
    if let TraceExportOf::Run { history_id } = of {
        let h = ws.history_entry(*history_id)?.ok_or_else(|| EngineError::new("not_found", format!("History entry {history_id} not found")))?;
        name(&h.connection_id);
        // A combined statement: its parts too.
        let mut group = match &h.group_id {
            Some(g) => ws.history_groups(std::slice::from_ref(g))?,
            None => vec![h.clone()],
        };
        if group.is_empty() {
            group.push(h);
        }
        for e in &group {
            name(&e.connection_id);
            queries.push(query(ws, e, ws.history_ai_step(e.id)?, include_text));
        }
    }
    Ok(json!({
        "databrain": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "exported_at": databrain_workspace::now_ms(),
        "text_included": include_text,
        "connections": connections.into_values().collect::<Vec<_>>(),
        "traces": out_traces,
        "queries": queries,
    }))
}

/// Write the export to `path` (where the user chose).
pub fn export_trace(state: &AppState, of: &TraceExportOf, include_text: bool, path: &str) -> Result<()> {
    let v = trace_export(state, of, include_text)?;
    std::fs::write(path, serde_json::to_vec_pretty(&v).unwrap_or_default()).map_err(|e| EngineError::new("internal", format!("Couldn't write {path}: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_says_its_code_only() {
        assert_eq!(error_code("ORA-00942: table or view does not exist"), Some("ORA-00942".into()));
        assert_eq!(error_code("ERROR: relation \"x\" does not exist (SQLSTATE 42P01)"), Some("SQLSTATE 42P01".into()));
        assert_eq!(error_code("Code: 60. DB::Exception: Table default.x doesn't exist"), Some("Code: 60".into()));
        assert_eq!(error_code("something went wrong"), None);
        assert_eq!(error_code("ERROR 1146 (42S02): Table 'shop.x' doesn't exist"), Some("ERROR 1146".into()));
        assert_eq!(error_code("Msg 208, Level 16: Invalid object name 'x'"), Some("Msg 208".into()));
        // A value that looks like a code is not one.
        assert_eq!(error_code("duplicate key value violates unique constraint DETAIL: Key (sku)=(ABC-12345) already exists"), None);
        assert_eq!(error_code("Violation of PRIMARY KEY. The duplicate key value is (INV-2024-0001)."), None);
        assert_eq!(shape("SELECT * FROM t", true), json!({"chars": 15, "kind": "select"}));
    }

    #[test]
    fn a_steps_sql_and_texts_are_left_out_unless_asked() {
        let d = json!({
            "args": {"sql": "select email from users where name = 'Ann'", "purpose": "Find Ann", "connection": "Shop"},
            "approval": {"by": "user", "question": "Run read-only query. Find Ann", "proposed_sql": "select 1", "approved_sql": "select 2", "edited": true},
            "error": "ORA-00942: table or view does not exist",
            "results": [{"rows": 1, "masked": ["email"]}],
        });
        let out = step_data(d.clone(), false).to_string();
        for leak in ["Ann", "select email", "table or view"] {
            assert!(!out.contains(leak), "{leak} in {out}");
        }
        assert!(out.contains("\"kind\":\"select\"") && out.contains("ORA-00942") && out.contains("\"masked\":[\"email\"]"), "{out}");
        // Nested arguments (a job's steps), a list of them, a new field: their shapes only.
        let nested = json!({
            "args": {"steps": [{"name": "load Ann", "sql": "insert into t select 'Ann'", "before_sql": "delete from t where n = 'Ann'"}], "list": ["Ann"]},
            "new_field": "Ann's text",
            "mentions": ["Ann's output"],
            "report": {"model": "gpt-5", "request_id": "req_1"},
            "outcome": "ok",
        });
        let out = step_data(nested, false);
        assert!(!out.to_string().contains("Ann"), "{out}");
        assert_eq!(out["args"]["steps"][0]["sql"]["kind"], "insert");
        assert_eq!((out["report"]["model"].as_str(), out["outcome"].as_str()), (Some("gpt-5"), Some("ok")));
        let kept = step_data(json!({"args": {"sql": "alter user bob identified by 'pw-1'"}}), true).to_string();
        assert!(kept.contains("alter user bob") && !kept.contains("pw-1"), "{kept}");
    }

    #[test]
    fn a_connection_is_named_without_its_address() {
        let mut c = databrain_connector_core::ConnectionConfig::new(databrain_connector_core::ConnectorKind::Postgres, databrain_auth::AuthMethod::None);
        c.host = Some("db7.Corp.example".into());
        assert_eq!(name_without_address("shop@DB7.corp.example", &c), "shop@…");
        assert_eq!(name_without_address("Sales prod", &c), "Sales prod");
        let mut f = databrain_connector_core::ConnectionConfig::new(databrain_connector_core::ConnectorKind::Sqlite, databrain_auth::AuthMethod::None);
        f.file_path = Some("/Users/ann/private/clients.db".into());
        assert_eq!(name_without_address("clients.db", &f), "…");
    }
}
