//! Open editor tabs and settings key/value storage.

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Result, Workspace};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct TabState {
    pub id: String,
    pub title: String,
    pub sql: String,
    #[serde(default)]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub saved_query_id: Option<String>,
    /// Set for notebook tabs.
    #[serde(default)]
    pub notebook_id: Option<String>,
    /// Set for output viewer tabs (output handle).
    #[serde(default)]
    pub output_ref: Option<String>,
    /// Manual commit: statements run in a transaction the user commits or
    /// rolls back (`Some(false)`); `None`/`Some(true)` = auto-commit.
    #[serde(default)]
    pub auto_commit: Option<bool>,
    /// The `.sql` file on disk the tab edits (Save writes it).
    #[serde(default)]
    pub file_path: Option<String>,
}

impl Workspace {
    // ---------------------------------------------------------------- tabs

    pub fn list_tabs(&self) -> Result<Vec<TabState>> {
        let c = self.conn.lock();
        let mut stmt =
            c.prepare("SELECT id, title, sql, connection_id, saved_query_id, notebook_id, output_ref, auto_commit, file_path FROM tabs ORDER BY order_idx")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(TabState {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    sql: r.get(2)?,
                    connection_id: r.get(3)?,
                    saved_query_id: r.get(4)?,
                    notebook_id: r.get(5)?,
                    output_ref: r.get(6)?,
                    auto_commit: r.get(7)?,
                    file_path: r.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Replace the stored tab set (called on change, debounced by the UI).
    pub fn save_tabs(&self, tabs: &[TabState]) -> Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM tabs", [])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO tabs (id, title, sql, connection_id, saved_query_id, order_idx, notebook_id, output_ref, auto_commit, file_path) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for (i, t) in tabs.iter().enumerate() {
                stmt.execute(params![
                    t.id,
                    t.title,
                    t.sql,
                    t.connection_id,
                    t.saved_query_id,
                    i as i64,
                    t.notebook_id,
                    t.output_ref,
                    t.auto_commit,
                    t.file_path
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    // ---------------------------------------------------------------- settings

    pub fn get_setting(&self, key: &str) -> Result<Option<serde_json::Value>> {
        let c = self.conn.lock();
        let v: Option<String> = c.query_row("SELECT value_json FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?;
        Ok(match v {
            Some(s) => Some(serde_json::from_str(&s)?),
            None => None,
        })
    }

    pub fn all_settings(&self) -> Result<serde_json::Map<String, serde_json::Value>> {
        let c = self.conn.lock();
        // Stop requests between processes aren't settings (`request_job_stop`).
        let prefix = crate::jobs::store::JOB_STOP_PREFIX;
        let mut stmt = c.prepare(&format!("SELECT key, value_json FROM settings WHERE substr(key, 1, {}) <> '{prefix}'", prefix.len()))?;
        let mut out = serde_json::Map::new();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, v) = row?;
            out.insert(k, serde_json::from_str(&v)?);
        }
        Ok(out)
    }

    pub fn set_setting(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO settings (key, value_json) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![key, serde_json::to_string(value)?],
        )?;
        Ok(())
    }
}

/// Setting: keep a trace of each statement and of the assistant's work
/// (docs/design/ai-and-query-trace.md §4.4). On unless set to `false`.
pub const TRACE_SETTING: &str = "trace_enabled";

impl Workspace {
    /// Whether traces are kept ([`TRACE_SETTING`]), read each time (the MCP
    /// server and the job runner follow a change made in the app).
    pub fn trace_enabled(&self) -> bool {
        self.get_setting(TRACE_SETTING).ok().flatten().and_then(|v| v.as_bool()).unwrap_or(true)
    }
}

/// Setting: read each session's id on the server when it opens ("Find runs
/// again on the server"), so Server details finds a run after its session
/// closed. Off unless set to `true`.
pub const TRACE_SESSION_IDS_SETTING: &str = "trace_session_ids";

impl Workspace {
    /// Whether [`TRACE_SESSION_IDS_SETTING`] is on.
    pub fn trace_session_ids(&self) -> bool {
        self.get_setting(TRACE_SESSION_IDS_SETTING).ok().flatten().and_then(|v| v.as_bool()).unwrap_or(false)
    }
}

/// Setting: stop a query the assistant or an MCP client runs after this
/// many seconds (0 = no limit). The app saves whole minutes, 1 to 1440.
pub const AI_QUERY_TIME_LIMIT_SETTING: &str = "ai_query_time_limit_secs";
/// Default for [`AI_QUERY_TIME_LIMIT_SETTING`]: 10 minutes.
pub const AI_QUERY_TIME_LIMIT_DEFAULT_SECS: u64 = 600;

impl Workspace {
    /// How long a query the assistant or an MCP client runs may take
    /// ([`AI_QUERY_TIME_LIMIT_SETTING`]), read each time (the MCP server
    /// follows a change made in the app). `None`: no limit (0 or less).
    /// Unset or unreadable: the default, never no limit. Fractions of a
    /// second are kept (tests use 0.2).
    pub fn ai_query_time_limit(&self) -> Option<std::time::Duration> {
        let saved = self.get_setting(AI_QUERY_TIME_LIMIT_SETTING).ok().flatten().and_then(|v| v.as_f64()).filter(|s| s.is_finite());
        match saved {
            Some(s) if s <= 0.0 => None,
            Some(s) => Some(std::time::Duration::try_from_secs_f64(s).unwrap_or(std::time::Duration::from_secs(AI_QUERY_TIME_LIMIT_DEFAULT_SECS))),
            None => Some(std::time::Duration::from_secs(AI_QUERY_TIME_LIMIT_DEFAULT_SECS)),
        }
    }
}
