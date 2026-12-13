//! Payloads of the events the app sends the UI that aren't a backend type of
//! their own. They derive `TS`, so the UI reads the generated types
//! (`ui/src/lib/bindings`) instead of a hand-written copy.

use databrain_ai::knowledge::IndexReport;
use databrain_ai::learn::LearnReport;
use databrain_auth::DeviceCodePrompt;
use databrain_query_engine::{ExportPhase, ExportProgress};
use serde::Serialize;

/// [`crate::ai_api::AUTH_EVENT`]: an interactive sign-in's steps.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthEvent {
    BrowserOpened {
        url: String,
    },
    DeviceCode {
        prompt: DeviceCodePrompt,
    },
    /// A terminal runs `command` (its short form).
    TerminalOpened {
        command: String,
        terminal: String,
    },
    /// No terminal could be opened (or the user runs it): show the command.
    RunCommand {
        command: String,
        reason: Option<String>,
    },
    Finished,
}

/// [`crate::ai_api::KNOWLEDGE_EVENT`]: a knowledge index run, and what was
/// learned from the query history.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KnowledgeEvent {
    Progress {
        connection_id: String,
        schema: String,
        done: usize,
        total: usize,
    },
    Finished {
        connection_id: String,
        report: IndexReport,
    },
    Cancelled {
        connection_id: String,
    },
    Failed {
        connection_id: String,
        error: String,
    },
    /// Joins or table usage learned from query history (no toast).
    Learned {
        connection_id: String,
        report: LearnReport,
    },
}

/// [`crate::api::LOAD_EVENT`]: rows a "Load into…" from the grid wrote so far.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct LoadProgressEvent {
    pub load_id: String,
    #[ts(type = "number")]
    pub done: u64,
    #[ts(type = "number")]
    pub total: u64,
}

/// [`crate::api::EXPORT_EVENT`]: a full export's stage, rows and bytes so far.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct ExportProgressEvent {
    pub export_id: String,
    pub phase: ExportPhase,
    #[ts(type = "number")]
    pub rows: u64,
    #[ts(type = "number")]
    pub bytes: u64,
}

impl ExportProgressEvent {
    pub fn new(export_id: &str, p: ExportProgress) -> Self {
        Self { export_id: export_id.to_string(), phase: p.phase, rows: p.rows, bytes: p.bytes }
    }
}

/// [`crate::api::ORACLE_AGENT_EVENT`]: the thin Oracle driver's first-use download.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OracleAgentEvent {
    Progress {
        #[ts(type = "number")]
        done: u64,
        #[ts(type = "number | null")]
        total: Option<u64>,
    },
    Finished {
        ok: bool,
    },
}

/// [`crate::updates::UPDATE_EVENT`]: bytes of the update downloaded so far
/// (`total` when known), then that it is installed.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
#[serde(untagged)]
pub enum UpdateProgress {
    Downloading {
        #[ts(type = "number")]
        downloaded: u64,
        #[ts(type = "number | null")]
        total: Option<u64>,
    },
    Finished {
        finished: bool,
    },
}

/// As the UI receives it.
pub fn payload(e: impl Serialize) -> serde_json::Value {
    serde_json::to_value(e).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The JSON the UI's handlers were written against.
    #[test]
    fn payloads_keep_their_shape() {
        assert_eq!(payload(AuthEvent::Finished), serde_json::json!({"type": "finished"}));
        assert_eq!(
            payload(AuthEvent::RunCommand { command: "kiro-cli login".into(), reason: None }),
            serde_json::json!({"type": "run_command", "command": "kiro-cli login", "reason": null})
        );
        assert_eq!(
            payload(KnowledgeEvent::Progress { connection_id: "c".into(), schema: "s".into(), done: 1, total: 2 }),
            serde_json::json!({"type": "progress", "connection_id": "c", "schema": "s", "done": 1, "total": 2})
        );
        assert_eq!(payload(OracleAgentEvent::Progress { done: 1, total: None }), serde_json::json!({"type": "progress", "done": 1, "total": null}));
        assert_eq!(payload(UpdateProgress::Downloading { downloaded: 5, total: Some(9) }), serde_json::json!({"downloaded": 5, "total": 9}));
        assert_eq!(payload(UpdateProgress::Finished { finished: true }), serde_json::json!({"finished": true}));
        let p = ExportProgress { phase: ExportPhase::Writing, rows: 3, bytes: 40 };
        assert_eq!(payload(ExportProgressEvent::new("e", p)), serde_json::json!({"export_id": "e", "phase": "writing", "rows": 3, "bytes": 40}));
        assert_eq!(payload(LoadProgressEvent { load_id: "l".into(), done: 1, total: 2 }), serde_json::json!({"load_id": "l", "done": 1, "total": 2}));
    }
}
