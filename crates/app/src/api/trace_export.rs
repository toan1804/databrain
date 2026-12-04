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

/// The first error code in `text`: `ORA-00942`, `SQLSTATE 42P01`, `Code: 60`.
fn error_code(text: &str) -> Option<String> {
    for w in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | ':')) {
        let (prefix, digits) = w.split_once('-').unwrap_or(("", ""));
        if (2..=6).contains(&prefix.len())
            && prefix.chars().all(|c| c.is_ascii_uppercase())
            && (3..=6).contains(&digits.len())
            && digits.chars().all(|c| c.is_ascii_digit())
        {
            return Some(w.to_string());
        }
    }
    let lower = text.to_ascii_lowercase();
    for key in ["sqlstate ", "code: "] {
        if let Some(i) = lower.find(key) {
            let code: String = text[i + key.len()..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
            if !code.is_empty() {
                return Some(format!("{}{code}", &text[i..i + key.len()]));
            }
        }
    }
    None
}

/// Every string in `v` redacted again (as History and the audit redact),
/// keys scrubbed.
fn redact(v: &Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::String(s) => *s = databrain_ai::trace::scrub_keys(&databrain_connector_core::sql::redact_text(s)),
            Value::Array(a) => a.iter_mut().for_each(walk),
            Value::Object(m) => m.values_mut().for_each(walk),
            _ => {}
        }
    }
    let mut v = databrain_workspace::redact_json(v);
    walk(&mut v);
    v
}

/// A step's data, with its SQL and texts left out (their shapes kept)
/// unless `text`.
fn step_data(mut d: Value, text: bool) -> Value {
    if text {
        return redact(&d);
    }
    let sql_keys = ["sql", "proposed_sql", "approved_sql"];
    fn shape_at(d: &mut Value, path: &[&str], sql: bool) {
        let mut cur = &mut *d;
        for p in &path[..path.len() - 1] {
            cur = &mut cur[*p];
        }
        let last = path[path.len() - 1];
        if let Some(s) = cur.get(last).and_then(Value::as_str).map(str::to_string) {
            cur[last] = shape(&s, sql);
        }
    }
    for k in sql_keys {
        shape_at(&mut d, &["args", k], true);
        shape_at(&mut d, &["approval", k], true);
    }
    shape_at(&mut d, &["approval", "question"], false);
    shape_at(&mut d, &["error"], false);
    // Kiro's own tools and any other text in the arguments: their length only.
    if let Some(m) = d.get_mut("args").and_then(Value::as_object_mut) {
        for v in m.values_mut() {
            if let Some(s) = v.as_str() {
                *v = json!({"chars": s.chars().count()});
            }
        }
    }
    d
}

fn step(s: &AiTraceStep, text: bool) -> Value {
    json!({
        "seq": s.seq,
        "kind": s.kind,
        "started_at": s.started_at,
        "duration_ms": s.duration_ms,
        "tool": s.tool,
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
        (json!(databrain_connector_core::sql::redact_text(&h.sql)), json!(h.error.as_deref().map(databrain_connector_core::sql::redact_text)))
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
            connections.entry(id.clone()).or_insert_with(|| json!({"id": c.id, "name": c.name, "kind": c.config.kind}));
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
            "end_reason": t.end_reason.as_deref().map(|r| if include_text { json!(databrain_ai::trace::scrub_keys(&databrain_connector_core::sql::redact_text(r))) } else { shape(r, false) }),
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
        let kept = step_data(json!({"args": {"sql": "alter user bob identified by 'pw-1'"}}), true).to_string();
        assert!(kept.contains("alter user bob") && !kept.contains("pw-1"), "{kept}");
    }
}
