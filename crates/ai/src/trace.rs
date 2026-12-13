//! The assistant's trace (docs/design/ai-and-query-trace.md §3): one per
//! app turn, its steps written as they happen and sent to the UI. A record
//! only: nothing reads it to decide.

use std::sync::Arc;

use databrain_workspace::{AiTraceStep, NewAiStep, NewAiTrace, Workspace};
use serde_json::{Value, json};

use crate::agent::{AgentEvent, AgentSink};
use crate::types::ModelReport;

/// Where a trace's steps go: the workspace, and the UI as they come.
pub struct Tracer {
    ws: Arc<Workspace>,
    id: String,
    /// Steps go to the UI as `AgentEvent::TraceStep` (none over MCP).
    sink: Option<(Arc<dyn AgentSink>, String, String)>,
}

/// `text` without what looks like an API key or a bearer token (a
/// provider's error may echo the key it was sent), for a trace. The
/// workspace's redaction runs on it too when it is written.
pub fn scrub_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        // `Bearer <token>` / `Basic <token>`: the word kept, the token not.
        if let Some(n) = ["bearer ", "basic "].iter().find(|p| rest.get(..p.len()).is_some_and(|w| w.eq_ignore_ascii_case(p))).map(|p| p.len()) {
            out.push_str(&rest[..n]);
            let end = rest[n..].find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ',').map_or(rest.len(), |i| n + i);
            out.push_str("***");
            rest = &rest[end..];
            continue;
        }
        // Key shapes: `sk-…` (OpenAI, Anthropic `sk-ant-`, proxies), `AIza…` (Google), `ksk_…` (Kiro).
        let starts = rest.starts_with("sk-") || rest.starts_with("AIza") || rest.starts_with("ksk_") || rest.starts_with("sk_");
        let boundary = out.chars().last().is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        if starts && boundary {
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(rest.len());
            if end >= 16 {
                out.push_str("***");
                rest = &rest[end..];
                continue;
            }
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl Tracer {
    /// Open trace `t` (traces on: the caller checked). `sink`: the UI's,
    /// with the conversation's session and run ids.
    pub fn open(ws: Arc<Workspace>, t: NewAiTrace, sink: Option<(Arc<dyn AgentSink>, String, String)>) -> Option<Arc<Self>> {
        if let Err(e) = ws.ai_trace_open(&t) {
            tracing::warn!("trace not kept: {e}");
            return None;
        }
        Some(Arc::new(Self { ws, id: t.id, sink }))
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    fn sent(&self, id: i64) {
        if let Some((sink, session_id, run_id)) = &self.sink
            && let Ok(Some(step)) = self.ws.ai_trace_step(id)
        {
            sink.emit(AgentEvent::TraceStep { session_id: session_id.clone(), run_id: run_id.clone(), step: Box::new(step) });
        }
    }

    /// Record a step; its id. A failed write loses the step, never the turn.
    pub fn add(&self, step: NewAiStep) -> Option<i64> {
        match self.ws.ai_trace_add_steps(&self.id, std::slice::from_ref(&step)) {
            Ok(ids) => {
                let id = ids.first().copied()?;
                self.sent(id);
                Some(id)
            }
            Err(e) => {
                tracing::warn!("trace step not kept: {e}");
                None
            }
        }
    }

    /// Fill in step `id` (begun with [`Self::add`]).
    pub fn finish(&self, id: i64, step: &NewAiStep) {
        match self.ws.ai_trace_finish_step(id, step) {
            Ok(()) => self.sent(id),
            Err(e) => tracing::warn!("trace step not kept: {e}"),
        }
    }

    /// End the trace: `done`, `failed`, `stopped` or `steps_limit`. Its
    /// last step isn't sent to the UI: the turn's `Finished` (or `Failed`)
    /// stays its last event, and the trace's view reads it from the workspace.
    pub fn end(&self, status: &str, reason: Option<&str>) {
        let reason = reason.map(scrub_keys);
        let reason = reason.as_deref();
        let end = NewAiStep { kind: "end".into(), started_at: now_ms(), data: json!({"status": status}), ..Default::default() };
        if let Err(e) = self.ws.ai_trace_add_steps(&self.id, std::slice::from_ref(&end)) {
            tracing::warn!("trace step not kept: {e}");
        }
        if let Err(e) = self.ws.ai_trace_end(&self.id, status, reason) {
            tracing::warn!("trace not ended: {e}");
        }
        // At most 50,000 steps kept across every trace: the oldest ended go.
        if let Err(e) = self.ws.ai_trace_cap(databrain_workspace::ai_trace::STEPS_MAX) {
            tracing::warn!("traces not capped: {e}");
        }
    }
}

/// One model request, as it went (`sent` → response → first event → done).
pub(crate) struct ModelStep {
    pub started_at: i64,
    sent: std::time::Instant,
    pub headers_ms: Option<u64>,
    pub first_ms: Option<u64>,
    pub report: ModelReport,
    pub chars_sent: usize,
    pub chars_received: usize,
    pub tool_calls: usize,
    pub dropped_results: usize,
}

impl ModelStep {
    pub fn start(chars_sent: usize, dropped_results: usize) -> Self {
        Self {
            started_at: now_ms(),
            sent: std::time::Instant::now(),
            headers_ms: None,
            first_ms: None,
            report: ModelReport::default(),
            chars_sent,
            chars_received: 0,
            tool_calls: 0,
            dropped_results,
        }
    }

    pub fn ms(&self) -> u64 {
        self.sent.elapsed().as_millis() as u64
    }

    /// The response arrived (the provider's status line).
    pub fn headers(&mut self) {
        self.headers_ms = Some(self.ms());
    }

    /// The first text or tool call.
    pub fn first(&mut self) {
        self.first_ms.get_or_insert_with(|| self.sent.elapsed().as_millis() as u64);
    }

    /// The step, with how it ended: `ok`, `empty`, `cut_off`, `error` (its
    /// text redacted when written), `cancelled`.
    pub fn step(&self, outcome: &str, stop_reason: Option<&str>, error: Option<&str>, provider_kind: &str, message_id: Option<i64>) -> NewAiStep {
        NewAiStep {
            kind: "model".into(),
            started_at: self.started_at,
            duration_ms: Some(self.ms() as i64),
            message_id,
            data: json!({
                "provider_kind": provider_kind,
                "report": self.report,
                "headers_ms": self.headers_ms,
                "first_ms": self.first_ms,
                "chars_sent": self.chars_sent,
                "chars_received": self.chars_received,
                "tool_calls": self.tool_calls,
                "results_dropped": self.dropped_results,
                "stop_reason": stop_reason,
                "outcome": outcome,
                "error": error.map(scrub_keys),
            }),
            ..Default::default()
        }
    }
}

/// The trace step of a tool call, from what the call recorded.
pub(crate) fn tool_step(begun: i64, ms: u64, tool: &str, connection_id: &str, args: &Value, record: &crate::tools::CallRecord, content: &str) -> NewAiStep {
    let error = content.strip_prefix("ERROR: ").map(|e| scrub_keys(&e.chars().take(600).collect::<String>()));
    NewAiStep {
        kind: "tool".into(),
        started_at: begun,
        duration_ms: Some(ms as i64),
        tool: Some(tool.into()),
        connection_id: Some(connection_id.into()),
        decision: record.decisions.last().cloned(),
        rule: (!record.rules.is_empty()).then(|| serde_json::to_value(&record.rules).unwrap_or(Value::Null)),
        audit_id: record.audit_ids.first().copied(),
        data: json!({
            "args": args,
            "decisions": record.decisions,
            "audit_ids": record.audit_ids,
            "approval": record.approval,
            "results": record.results,
            "time_limit_secs": record.time_limit_secs,
            "chars": content.chars().count(),
            "cut": content.chars().count() > crate::agent::TOOL_RESULT_CHARS,
            "error": error,
        }),
        ..Default::default()
    }
}

/// A step's data, for tests and the UI: `data[key]`.
pub fn data<'a>(s: &'a AiTraceStep, key: &str) -> &'a Value {
    &s.data[key]
}

#[cfg(test)]
mod tests {
    use super::scrub_keys;

    /// Keys a provider's error may echo are taken out; other text stays.
    #[test]
    fn keys_in_provider_errors_are_scrubbed() {
        for (text, want) in [
            ("Incorrect API key provided: sk-proj-AbCdEf0123456789xyzXYZ.", "Incorrect API key provided: ***."),
            ("invalid x-api-key sk-ant-api03-Zz9_8yy-77777777777777", "invalid x-api-key ***"),
            ("API key not valid: AIzaSyD-abcdefghijklmnopqrstu (400)", "API key not valid: *** (400)"),
            ("Authorization: Bearer tok123.abc failed", "Authorization: Bearer *** failed"),
            ("AUTHORIZATION: BEARER tok123.abc", "AUTHORIZATION: BEARER ***"),
            ("bad ksk_0123456789abcdef0123", "bad ***"),
        ] {
            assert_eq!(scrub_keys(text), want, "{text}");
        }
        // Not keys: short, or inside a word.
        for text in ["sk-short", "task-scheduler-01234567890123 ran", "the risk-free rate", "deep tissue"] {
            assert_eq!(scrub_keys(text), text);
        }
        // Linear: a long text (an exported trace's) is not read again per character.
        let long = "é select 1 ".repeat(200_000);
        let t = std::time::Instant::now();
        assert_eq!(scrub_keys(&long), long);
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
    }
}
