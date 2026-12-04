//! Traces of the assistant's work (docs/design/ai-and-query-trace.md §3,
//! §5.1): one `ai_traces` row per app turn (or MCP server process), its
//! steps in `ai_trace_steps`. Every text is redacted before it is written;
//! no result value is ever in one.

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::ai::redact_json;
use crate::{Result, Workspace, now_ms};

/// Most bytes a step's `data_json` keeps.
pub const STEP_DATA_MAX: usize = 8192;
/// Longest text kept in a step's data (SQL, a question).
const TEXT_MAX: usize = 4096;
/// Steps a page of [`Workspace::ai_trace_steps`] holds at most.
pub const STEPS_PAGE: u32 = 200;
/// Most steps kept across every trace ([`Workspace::ai_trace_cap`]).
pub const STEPS_MAX: i64 = 50_000;

#[derive(Debug, Clone, Default)]
pub struct NewAiTrace {
    pub id: String,
    /// The conversation (app); `None` over MCP.
    pub session_id: Option<String>,
    /// `app` or `mcp`.
    pub caller: String,
    /// The process (`running_queries.owner`).
    pub owner: String,
    /// The MCP client's `name version`.
    pub client: Option<String>,
    pub provider_id: Option<String>,
    pub provider_kind: Option<String>,
    pub model: Option<String>,
    pub connection_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct AiTrace {
    pub id: String,
    pub session_id: Option<String>,
    pub caller: String,
    pub owner: String,
    pub client: Option<String>,
    pub provider_id: Option<String>,
    pub provider_kind: Option<String>,
    pub model: Option<String>,
    pub connection_id: Option<String>,
    #[ts(as = "f64")]
    pub started_at: i64,
    #[ts(as = "Option<f64>")]
    pub ended_at: Option<i64>,
    /// `done`, `failed`, `stopped`, `steps_limit`.
    pub status: Option<String>,
    pub end_reason: Option<String>,
    /// Steps it has.
    pub steps: u32,
}

/// One step of a trace, as recorded.
#[derive(Debug, Clone, Default)]
pub struct NewAiStep {
    /// `user`, `model`, `tool`, `agent_tool`, `answer`, `end`, `summary`.
    pub kind: String,
    pub started_at: i64,
    pub duration_ms: Option<i64>,
    pub tool: Option<String>,
    pub connection_id: Option<String>,
    /// The audit's decision words (`allowed`, `approved`, `blocked`…).
    pub decision: Option<String>,
    /// The rules that decided it (`policy::Rule` codes, JSON).
    pub rule: Option<serde_json::Value>,
    pub audit_id: Option<i64>,
    pub message_id: Option<i64>,
    pub group_id: Option<String>,
    /// The rest (timings, the model's report, the approval, the result's
    /// shape): redacted and cut to [`STEP_DATA_MAX`] when written.
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct AiTraceStep {
    #[ts(as = "f64")]
    pub id: i64,
    pub trace_id: String,
    pub seq: u32,
    pub kind: String,
    #[ts(as = "f64")]
    pub started_at: i64,
    #[ts(as = "Option<f64>")]
    pub duration_ms: Option<i64>,
    pub tool: Option<String>,
    pub connection_id: Option<String>,
    pub decision: Option<String>,
    #[ts(type = "unknown")]
    pub rule: Option<serde_json::Value>,
    #[ts(as = "Option<f64>")]
    pub audit_id: Option<i64>,
    #[ts(as = "Option<f64>")]
    pub message_id: Option<i64>,
    pub group_id: Option<String>,
    #[ts(type = "Record<string, unknown>")]
    pub data: serde_json::Value,
}

/// `v` redacted, its long texts cut, and at most [`STEP_DATA_MAX`] bytes.
pub fn step_data(v: &serde_json::Value) -> String {
    fn cut(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::String(s) if s.len() > TEXT_MAX => {
                let end = (0..=TEXT_MAX).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0);
                s.truncate(end);
                s.push('…');
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(cut),
            serde_json::Value::Object(m) => m.values_mut().for_each(cut),
            _ => {}
        }
    }
    let mut v = redact_json(v);
    cut(&mut v);
    let s = serde_json::to_string(&v).unwrap_or_else(|_| "{}".into());
    if s.len() <= STEP_DATA_MAX {
        return s;
    }
    // Still too long: the arguments go first (the audit keeps them whole).
    if let serde_json::Value::Object(m) = &mut v {
        m.remove("args");
        m.insert("cut".into(), serde_json::Value::Bool(true));
    }
    let s = serde_json::to_string(&v).unwrap_or_else(|_| "{}".into());
    if s.len() <= STEP_DATA_MAX { s } else { r#"{"cut":true}"#.into() }
}

fn step_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AiTraceStep> {
    let json = |i: usize| -> rusqlite::Result<Option<serde_json::Value>> { Ok(r.get::<_, Option<String>>(i)?.and_then(|t| serde_json::from_str(&t).ok())) };
    Ok(AiTraceStep {
        id: r.get(0)?,
        trace_id: r.get(1)?,
        seq: r.get(2)?,
        kind: r.get(3)?,
        started_at: r.get(4)?,
        duration_ms: r.get(5)?,
        tool: r.get(6)?,
        connection_id: r.get(7)?,
        decision: r.get(8)?,
        rule: json(9)?,
        audit_id: r.get(10)?,
        message_id: r.get(11)?,
        group_id: r.get(12)?,
        data: json(13)?.unwrap_or(serde_json::Value::Null),
    })
}

const STEP_COLUMNS: &str = "id, trace_id, seq, kind, started_at, duration_ms, tool, connection_id, decision, rule, audit_id, message_id, group_id, data_json";

impl Workspace {
    /// Begin a trace (its start is now).
    pub fn ai_trace_open(&self, t: &NewAiTrace) -> Result<()> {
        self.conn.lock().execute(
            "INSERT OR IGNORE INTO ai_traces (id, session_id, caller, owner, client, provider_id, provider_kind, model, connection_id, started_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![t.id, t.session_id, t.caller, t.owner, t.client, t.provider_id, t.provider_kind, t.model, t.connection_id, now_ms()],
        )?;
        Ok(())
    }

    /// End trace `id`: how (`done`, `failed`, `stopped`, `steps_limit`), and why (redacted).
    pub fn ai_trace_end(&self, id: &str, status: &str, reason: Option<&str>) -> Result<()> {
        let reason = reason.map(databrain_connector_core::sql::redact_text);
        self.conn.lock().execute("UPDATE ai_traces SET ended_at = ?2, status = ?3, end_reason = ?4 WHERE id = ?1", params![id, now_ms(), status, reason])?;
        Ok(())
    }

    /// Add steps to trace `trace_id`, in one transaction, after its last;
    /// their ids, in order.
    pub fn ai_trace_add_steps(&self, trace_id: &str, steps: &[NewAiStep]) -> Result<Vec<i64>> {
        let mut c = self.conn.lock();
        // Immediate: the next seq is read and taken under the write lock
        // (the MCP server or `dbr` may write this workspace too).
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut seq: i64 = tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM ai_trace_steps WHERE trace_id = ?1", [trace_id], |r| r.get(0))?;
        let mut ids = Vec::with_capacity(steps.len());
        {
            let mut ins = tx.prepare_cached(
                "INSERT INTO ai_trace_steps (trace_id, seq, kind, started_at, duration_ms, tool, connection_id, decision, rule, audit_id, message_id, group_id, data_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )?;
            for s in steps {
                seq += 1;
                ins.execute(params![
                    trace_id,
                    seq,
                    s.kind,
                    s.started_at,
                    s.duration_ms,
                    s.tool,
                    s.connection_id,
                    s.decision,
                    s.rule.as_ref().map(|r| r.to_string()),
                    s.audit_id,
                    s.message_id,
                    s.group_id,
                    step_data(&s.data),
                ])?;
                ids.push(tx.last_insert_rowid());
            }
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Fill in step `id` begun earlier (a tool call: begun before it ran,
    /// so its queries can name it): everything but its kind and start.
    pub fn ai_trace_finish_step(&self, id: i64, s: &NewAiStep) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE ai_trace_steps SET duration_ms = ?2, tool = ?3, connection_id = ?4, decision = ?5, rule = ?6, audit_id = ?7, message_id = ?8, group_id = ?9, data_json = ?10 WHERE id = ?1",
            params![id, s.duration_ms, s.tool, s.connection_id, s.decision, s.rule.as_ref().map(|r| r.to_string()), s.audit_id, s.message_id, s.group_id, step_data(&s.data)],
        )?;
        Ok(())
    }

    /// A conversation's turns' traces, in order.
    pub fn ai_traces_of_session(&self, session_id: &str) -> Result<Vec<AiTrace>> {
        self.ai_traces_where("t.session_id = ?1 ORDER BY t.started_at, t.id", params![session_id])
    }

    /// Trace `id`.
    pub fn ai_trace(&self, id: &str) -> Result<Option<AiTrace>> {
        Ok(self.ai_traces_where("t.id = ?1", params![id])?.pop())
    }

    fn ai_traces_where(&self, cond: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<AiTrace>> {
        let c = self.conn.lock();
        let mut st = c.prepare_cached(&format!(
            "SELECT t.id, t.session_id, t.caller, t.owner, t.client, t.provider_id, t.provider_kind, t.model, t.connection_id, t.started_at, t.ended_at, t.status, t.end_reason, \
             (SELECT COUNT(*) FROM ai_trace_steps s WHERE s.trace_id = t.id) FROM ai_traces t WHERE {cond}"
        ))?;
        let rows = st
            .query_map(args, |r| {
                Ok(AiTrace {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    caller: r.get(2)?,
                    owner: r.get(3)?,
                    client: r.get(4)?,
                    provider_id: r.get(5)?,
                    provider_kind: r.get(6)?,
                    model: r.get(7)?,
                    connection_id: r.get(8)?,
                    started_at: r.get(9)?,
                    ended_at: r.get(10)?,
                    status: r.get(11)?,
                    end_reason: r.get(12)?,
                    steps: r.get(13)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// A page of trace `trace_id`'s steps, oldest first: the newest
    /// `limit` (at most [`STEPS_PAGE`]) before `before_seq` (the newest when none).
    pub fn ai_trace_steps(&self, trace_id: &str, before_seq: Option<u32>, limit: u32) -> Result<Vec<AiTraceStep>> {
        let c = self.conn.lock();
        let mut st = c.prepare_cached(&format!("SELECT {STEP_COLUMNS} FROM ai_trace_steps WHERE trace_id = ?1 AND seq < ?2 ORDER BY seq DESC LIMIT ?3"))?;
        let mut rows = st
            .query_map(params![trace_id, before_seq.map_or(i64::MAX, i64::from), limit.clamp(1, STEPS_PAGE)], step_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.reverse();
        Ok(rows)
    }

    /// Step `id`, and the trace it is in.
    pub fn ai_trace_step(&self, id: i64) -> Result<Option<AiTraceStep>> {
        let c = self.conn.lock();
        Ok(c.query_row(&format!("SELECT {STEP_COLUMNS} FROM ai_trace_steps WHERE id = ?1"), [id], step_row).optional()?)
    }

    /// The step that ran history entry `history_id` (an assistant's or an
    /// MCP client's query), when it was traced.
    pub fn history_ai_step(&self, history_id: i64) -> Result<Option<i64>> {
        let c = self.conn.lock();
        Ok(c.query_row("SELECT ai_step FROM query_history WHERE id = ?1", [history_id], |r| r.get::<_, Option<i64>>(0)).optional()?.flatten())
    }

    /// The history entries step `step_id` ran (its statements, or a
    /// combined query's join and parts), newest first.
    pub fn history_of_ai_step(&self, step_id: i64) -> Result<Vec<crate::HistoryEntry>> {
        let c = self.conn.lock();
        let mut st = c.prepare_cached(&format!(
            "SELECT {} FROM query_history h LEFT JOIN connections c ON c.id = h.connection_id WHERE h.ai_step = ?1 ORDER BY h.id DESC LIMIT 100",
            crate::history::HISTORY_COLUMNS
        ))?;
        let rows = st.query_map([step_id], crate::history::history_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Keep trace `trace_id`'s newest `keep` steps in full; fold the older
    /// ones into one `summary` step per tool (and per kind for the others):
    /// how many, refused, who approved, errors, stopped by the time limit,
    /// total and longest time, first and last time, the audit ids they
    /// cover. Summaries already there take the new counts in. How many
    /// steps were folded.
    pub fn ai_trace_fold(&self, trace_id: &str, keep: usize) -> Result<usize> {
        let mut c = self.conn.lock();
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n: i64 = tx.query_row("SELECT COUNT(*) FROM ai_trace_steps WHERE trace_id = ?1 AND kind <> 'summary'", [trace_id], |r| r.get(0))?;
        let fold = (n as usize).saturating_sub(keep);
        if fold == 0 {
            return Ok(0);
        }
        let old: Vec<AiTraceStep> = tx
            .prepare(&format!("SELECT {STEP_COLUMNS} FROM ai_trace_steps WHERE trace_id = ?1 AND kind <> 'summary' ORDER BY seq LIMIT ?2"))?
            .query_map(params![trace_id, fold as i64], step_row)?
            .collect::<rusqlite::Result<_>>()?;
        let summaries: Vec<AiTraceStep> = tx
            .prepare(&format!("SELECT {STEP_COLUMNS} FROM ai_trace_steps WHERE trace_id = ?1 AND kind = 'summary'"))?
            .query_map([trace_id], step_row)?
            .collect::<rusqlite::Result<_>>()?;
        // By tool (or kind): the counts so far.
        let mut by: std::collections::BTreeMap<String, (Option<i64>, serde_json::Value)> =
            summaries.into_iter().map(|s| (s.data["of"].as_str().unwrap_or_default().to_string(), (Some(s.id), s.data))).collect();
        for s in &old {
            let of = s.tool.clone().unwrap_or_else(|| s.kind.clone());
            let e = by.entry(of.clone()).or_insert_with(|| {
                (None, serde_json::json!({"of": of, "kind": s.kind, "calls": 0, "refused": 0, "errors": 0, "time_limit": 0, "total_ms": 0, "longest_ms": 0, "approved_by": {}}))
            });
            let d = &mut e.1;
            let add = |d: &mut serde_json::Value, k: &str, n: i64| d[k] = serde_json::json!(d[k].as_i64().unwrap_or(0) + n);
            add(d, "calls", 1);
            if matches!(s.decision.as_deref(), Some("blocked" | "denied")) {
                add(d, "refused", 1);
            }
            if let Some(err) = s.data["error"].as_str() {
                add(d, "errors", 1);
                if err.contains("query time limit") {
                    add(d, "time_limit", 1);
                }
            }
            if let Some(by) = s.data["approval"]["by"].as_str() {
                let n = d["approved_by"][by].as_i64().unwrap_or(0);
                d["approved_by"][by] = serde_json::json!(n + 1);
            }
            let ms = s.duration_ms.unwrap_or(0);
            add(d, "total_ms", ms);
            d["longest_ms"] = serde_json::json!(d["longest_ms"].as_i64().unwrap_or(0).max(ms));
            d["first_at"] = serde_json::json!(d["first_at"].as_i64().map_or(s.started_at, |f| f.min(s.started_at)));
            d["last_at"] = serde_json::json!(d["last_at"].as_i64().map_or(s.started_at, |l| l.max(s.started_at)));
            if let Some(a) = s.audit_id {
                d["audit_from"] = serde_json::json!(d["audit_from"].as_i64().map_or(a, |f| f.min(a)));
                d["audit_to"] = serde_json::json!(d["audit_to"].as_i64().map_or(a, |t| t.max(a)));
            }
        }
        let last = old.last().map_or(0, |s| s.seq);
        tx.execute("DELETE FROM ai_trace_steps WHERE trace_id = ?1 AND kind <> 'summary' AND seq <= ?2", params![trace_id, last])?;
        for (of, (id, d)) in by {
            let first = d["first_at"].as_i64().unwrap_or(0);
            let total = d["total_ms"].as_i64();
            match id {
                Some(id) => {
                    tx.execute(
                        "UPDATE ai_trace_steps SET started_at = ?2, duration_ms = ?3, data_json = ?4 WHERE id = ?1",
                        params![id, first, total, d.to_string()],
                    )?;
                }
                // Before every step kept (seq 0), as the oldest.
                None => {
                    tx.execute(
                        "INSERT INTO ai_trace_steps (trace_id, seq, kind, started_at, duration_ms, tool, data_json) VALUES (?1, 0, 'summary', ?2, ?3, ?4, ?5)",
                        params![trace_id, first, total, of, d.to_string()],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(fold)
    }

    /// At most `max` steps across every trace: past it the traces that
    /// ended first go first, then open ones with no step for a day (their
    /// process was killed), with their steps (the audit keeps every call).
    /// How many traces went.
    pub fn ai_trace_cap(&self, max: i64) -> Result<usize> {
        let mut c = self.conn.lock();
        // Counted first without the write lock: under the cap (nearly
        // always) a turn's end takes no lock from the MCP process.
        let total: i64 = c.query_row("SELECT COUNT(*) FROM ai_trace_steps", [], |r| r.get(0))?;
        if total <= max {
            return Ok(0);
        }
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut total: i64 = tx.query_row("SELECT COUNT(*) FROM ai_trace_steps", [], |r| r.get(0))?;
        let stale = now_ms() - 24 * 3600 * 1000;
        let old: Vec<(String, i64)> = tx
            .prepare(
                "SELECT id, n FROM ( \
                   SELECT t.id, (SELECT COUNT(*) FROM ai_trace_steps s WHERE s.trace_id = t.id) AS n, \
                          COALESCE(t.ended_at, (SELECT MAX(s.started_at + COALESCE(s.duration_ms, 0)) FROM ai_trace_steps s WHERE s.trace_id = t.id), t.started_at) AS last, \
                          t.ended_at IS NULL AS open \
                   FROM ai_traces t) \
                 WHERE open = 0 OR last < ?1 \
                 ORDER BY open, last, id",
            )?
            .query_map([stale], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut gone = 0;
        for (id, n) in old {
            if total <= max {
                break;
            }
            tx.execute("DELETE FROM ai_trace_steps WHERE trace_id = ?1", [&id])?;
            tx.execute("DELETE FROM ai_traces WHERE id = ?1", [&id])?;
            total -= n;
            gone += 1;
        }
        tx.commit()?;
        Ok(gone)
    }

    /// MCP servers' traces (one per server process), newest first.
    pub fn ai_mcp_traces(&self, limit: u32) -> Result<Vec<AiTrace>> {
        self.ai_traces_where("t.caller = 'mcp' ORDER BY t.started_at DESC, t.id DESC LIMIT ?1", params![limit])
    }

    /// Delete MCP servers' traces last active before `cutoff` (ms): ended,
    /// or with no step since (a server running for longer than the
    /// retention keeps its trace while it records), and their steps.
    pub(crate) fn prune_mcp_traces(&self, cutoff: i64) -> Result<usize> {
        let c = self.conn.lock();
        let ids: Vec<String> = c
            .prepare(
                "SELECT t.id FROM ai_traces t WHERE t.caller = 'mcp' \
                 AND COALESCE(t.ended_at, (SELECT MAX(s.started_at + COALESCE(s.duration_ms, 0)) FROM ai_trace_steps s WHERE s.trace_id = t.id), t.started_at) < ?1",
            )?
            .query_map([cutoff], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in &ids {
            c.execute("DELETE FROM ai_trace_steps WHERE trace_id = ?1", [id])?;
            c.execute("DELETE FROM ai_traces WHERE id = ?1", [id])?;
        }
        Ok(ids.len())
    }

    /// Delete the traces of conversation `session_id` and their steps.
    pub(crate) fn delete_ai_traces_of(c: &rusqlite::Connection, session_id: &str) -> rusqlite::Result<()> {
        c.execute("DELETE FROM ai_trace_steps WHERE trace_id IN (SELECT id FROM ai_traces WHERE session_id = ?1)", [session_id])?;
        c.execute("DELETE FROM ai_traces WHERE session_id = ?1", [session_id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws_with_session() -> (Workspace, String) {
        let ws = Workspace::open_in_memory().unwrap();
        let s = ws
            .save_ai_session(crate::AiSessionRecord {
                id: String::new(),
                title: "t".into(),
                connection_id: None,
                provider_id: None,
                model: None,
                created_at: 0,
                updated_at: 0,
            })
            .unwrap();
        (ws, s.id)
    }

    /// A turn's trace keeps its steps in order, pages from the newest, and
    /// goes with its conversation.
    #[test]
    fn a_trace_keeps_its_steps_and_goes_with_its_conversation() {
        let (ws, sid) = ws_with_session();
        ws.ai_trace_open(&NewAiTrace { id: "run-1".into(), session_id: Some(sid.clone()), caller: "app".into(), owner: "app:1".into(), ..Default::default() })
            .unwrap();
        let steps: Vec<NewAiStep> = (0..250)
            .map(|i| NewAiStep {
                kind: if i == 0 { "user".into() } else { "tool".into() },
                started_at: i,
                data: serde_json::json!({"i": i}),
                ..Default::default()
            })
            .collect();
        let ids = ws.ai_trace_add_steps("run-1", &steps).unwrap();
        assert_eq!(ids.len(), 250);
        let newest = ws.ai_trace_steps("run-1", None, 200).unwrap();
        assert_eq!((newest.len(), newest[0].seq, newest[199].seq), (200, 51, 250), "the newest 200, oldest first");
        let older = ws.ai_trace_steps("run-1", Some(51), 200).unwrap();
        assert_eq!((older.len(), older[0].seq, older[49].seq), (50, 1, 50));
        ws.ai_trace_finish_step(
            ids[1],
            &NewAiStep {
                duration_ms: Some(12),
                decision: Some("allowed".into()),
                rule: Some(serde_json::json!([{"code": "auto_read"}])),
                ..Default::default()
            },
        )
        .unwrap();
        let s = ws.ai_trace_step(ids[1]).unwrap().unwrap();
        assert_eq!((s.kind.as_str(), s.duration_ms, s.decision.as_deref()), ("tool", Some(12), Some("allowed")));
        assert_eq!(s.rule, Some(serde_json::json!([{"code": "auto_read"}])));
        ws.ai_trace_end("run-1", "done", None).unwrap();
        let t = ws.ai_traces_of_session(&sid).unwrap();
        assert_eq!((t.len(), t[0].steps, t[0].status.as_deref()), (1, 250, Some("done")));
        assert!(t[0].ended_at.is_some());
        ws.delete_ai_session(&sid).unwrap();
        assert!(ws.ai_traces_of_session(&sid).unwrap().is_empty());
        assert!(ws.ai_trace_steps("run-1", None, 200).unwrap().is_empty(), "its steps went too");
    }

    /// A step's data is redacted, its long texts cut, and never over the cap.
    #[test]
    fn step_data_is_redacted_and_bounded() {
        let v = serde_json::json!({"args": {"sql": "ALTER USER bob IDENTIFIED BY 'pw-9'"}, "note": "x"});
        let s = step_data(&v);
        assert!(!s.contains("pw-9") && s.contains("***"), "{s}");
        let long = serde_json::json!({"args": {"sql": "é".repeat(5000)}, "kind": "tool"});
        let s = step_data(&long);
        assert!(s.len() <= STEP_DATA_MAX && s.contains('…'), "{}", s.len());
        let many = serde_json::json!({"args": (0..10).map(|i| format!("{i}{}", "y".repeat(3000))).collect::<Vec<_>>(), "kind": "tool"});
        let s = step_data(&many);
        assert!(s.len() <= STEP_DATA_MAX && s.contains("\"cut\":true") && s.contains("\"kind\":\"tool\""), "{s}");
    }

    /// A busy trace keeps its newest steps in full; the older ones fold
    /// into one summary per tool whose counts add up, again and again.
    #[test]
    fn old_steps_fold_into_summaries_that_add_up() {
        let ws = Workspace::open_in_memory().unwrap();
        ws.ai_trace_open(&NewAiTrace {
            id: "mcp-1".into(),
            caller: "mcp".into(),
            owner: "mcp:1".into(),
            client: Some("Claude 1.0".into()),
            ..Default::default()
        })
        .unwrap();
        let step = |i: i64| NewAiStep {
            kind: "tool".into(),
            started_at: 1000 + i,
            duration_ms: Some(i % 7),
            tool: Some(if i % 5 == 0 { "run_query" } else { "list_tables" }.into()),
            decision: Some(if i % 10 == 0 { "blocked" } else { "allowed" }.into()),
            audit_id: Some(i + 1),
            data: if i % 25 == 0 {
                serde_json::json!({"error": "Stopped after 1 s (the query time limit…)", "approval": {"by": "mcp_client"}})
            } else {
                serde_json::json!({})
            },
            ..Default::default()
        };
        let steps: Vec<_> = (0..2500).map(step).collect();
        ws.ai_trace_add_steps("mcp-1", &steps).unwrap();
        assert_eq!(ws.ai_trace_fold("mcp-1", 2000).unwrap(), 500);
        let summaries = |ws: &Workspace| -> Vec<AiTraceStep> { ws.ai_trace_steps("mcp-1", Some(1), 200).unwrap() };
        let s = summaries(&ws);
        assert_eq!(s.iter().map(|x| x.tool.clone().unwrap()).collect::<Vec<_>>(), ["list_tables", "run_query"]);
        let sum = |k: &str| s.iter().map(|x| x.data[k].as_i64().unwrap()).sum::<i64>();
        assert_eq!(sum("calls"), 500);
        assert_eq!(sum("refused"), 50);
        assert_eq!((sum("errors"), sum("time_limit")), (20, 20));
        let rq = s.iter().find(|x| x.tool.as_deref() == Some("run_query")).unwrap();
        assert_eq!(rq.data["approved_by"]["mcp_client"], 20);
        assert_eq!((rq.data["audit_from"].as_i64(), rq.data["audit_to"].as_i64()), (Some(1), Some(496)));
        let all: Vec<AiTraceStep> = (0..20).flat_map(|p| ws.ai_trace_steps("mcp-1", Some(2501 - p * 100), 100).unwrap()).collect();
        assert!(all.iter().filter(|x| x.kind == "tool").count() <= 2000);
        assert_eq!(ws.ai_trace("mcp-1").unwrap().unwrap().steps, 2002, "2,000 kept and 2 summaries");
        // Again: the summaries take the new counts in.
        ws.ai_trace_add_steps("mcp-1", &(2500..2600).map(step).collect::<Vec<_>>()).unwrap();
        assert_eq!(ws.ai_trace_fold("mcp-1", 2000).unwrap(), 100);
        let s = summaries(&ws);
        assert_eq!((s.len(), s.iter().map(|x| x.data["calls"].as_i64().unwrap()).sum::<i64>()), (2, 600));
        // Nothing to fold: nothing changes.
        assert_eq!(ws.ai_trace_fold("mcp-1", 2000).unwrap(), 0);
        assert_eq!(ws.ai_mcp_traces(10).unwrap()[0].client.as_deref(), Some("Claude 1.0"));
    }

    /// MCP traces go past the retention by their last activity: one still
    /// recording stays, however long ago it began.
    #[test]
    fn mcp_traces_are_pruned_by_their_last_activity() {
        let ws = Workspace::open_in_memory().unwrap();
        for id in ["old", "busy"] {
            ws.ai_trace_open(&NewAiTrace { id: id.into(), caller: "mcp".into(), owner: "mcp:1".into(), ..Default::default() }).unwrap();
        }
        let now = now_ms();
        ws.ai_trace_add_steps("old", &[NewAiStep { kind: "tool".into(), started_at: now - 10_000, ..Default::default() }]).unwrap();
        ws.ai_trace_add_steps("busy", &[NewAiStep { kind: "tool".into(), started_at: now, ..Default::default() }]).unwrap();
        ws.conn.lock().execute("UPDATE ai_traces SET started_at = ?1", [now - 20_000]).unwrap();
        assert_eq!(ws.prune_mcp_traces(now - 5_000).unwrap(), 1);
        let left: Vec<String> = ws.ai_mcp_traces(10).unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(left, ["busy"]);
        assert!(ws.ai_trace_steps("old", None, 10).unwrap().is_empty());
    }

    /// Past the cap, the traces that ended first go first (not those that
    /// started first); an open one stays unless it has had no step for a day.
    #[test]
    fn the_step_cap_drops_the_oldest_ended_traces() {
        let ws = Workspace::open_in_memory().unwrap();
        let now = now_ms();
        // (id, started, ended): "long" started first but ended last.
        for (id, at, end) in [("a", 10, Some(20)), ("b", 11, Some(30)), ("long", 1, Some(40)), ("open", 0, None), ("c", 12, Some(50))] {
            ws.ai_trace_open(&NewAiTrace { id: id.into(), caller: "app".into(), owner: "app:1".into(), ..Default::default() }).unwrap();
            ws.ai_trace_add_steps(id, &(0..10).map(|i| NewAiStep { kind: "tool".into(), started_at: now + i, ..Default::default() }).collect::<Vec<_>>())
                .unwrap();
            ws.conn.lock().execute("UPDATE ai_traces SET started_at = ?2, ended_at = ?3 WHERE id = ?1", rusqlite::params![id, at, end]).unwrap();
        }
        assert_eq!(ws.ai_trace_cap(50).unwrap(), 0, "under the cap");
        assert_eq!(ws.ai_trace_cap(30).unwrap(), 2, "a and b");
        assert!(ws.ai_trace("a").unwrap().is_none() && ws.ai_trace("b").unwrap().is_none());
        assert!(ws.ai_trace("long").unwrap().is_some(), "ended after b, though it started first");
        assert_eq!(ws.ai_trace_cap(5).unwrap(), 2, "only ended ones go");
        assert!(ws.ai_trace("open").unwrap().is_some());
        // An open trace whose process was killed a day ago goes too.
        ws.conn.lock().execute("UPDATE ai_trace_steps SET started_at = ?1 WHERE trace_id = 'open'", [now - 25 * 3600 * 1000]).unwrap();
        assert_eq!(ws.ai_trace_cap(5).unwrap(), 1);
        assert!(ws.ai_trace("open").unwrap().is_none());
    }
}
