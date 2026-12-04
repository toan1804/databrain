//! Query history: entries, search, retention and clearing.

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Origin, Result, Workspace, now_ms};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Success,
    Error,
    Cancelled,
}

impl RunStatus {
    fn as_str(self) -> &'static str {
        match self {
            RunStatus::Success => "success",
            RunStatus::Error => "error",
            RunStatus::Cancelled => "cancelled",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "error" => RunStatus::Error,
            "cancelled" => RunStatus::Cancelled,
            _ => RunStatus::Success,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct HistoryEntry {
    #[ts(as = "f64")]
    pub id: i64,
    #[serde(default)]
    pub origin: Origin,
    pub connection_id: Option<String>,
    pub connection_name: Option<String>,
    pub sql: String,
    #[ts(as = "f64")]
    pub started_at: i64,
    #[ts(as = "f64")]
    pub duration_ms: i64,
    #[ts(as = "Option<f64>")]
    pub rows: Option<i64>,
    pub status: RunStatus,
    pub error: Option<String>,
    /// Output produced by this statement (`r12`) and its result id.
    #[serde(default)]
    pub output_handle: Option<String>,
    #[serde(default)]
    pub result_id: Option<String>,
    /// A combined statement's join and its parts share one
    /// (`{job}:{statement index}`); History folds them together.
    #[serde(default)]
    pub group_id: Option<String>,
    /// The group's join (the combined statement); its other entries are its parts.
    #[serde(default)]
    pub group_join: bool,
}

#[derive(Debug, Clone, Default)]
pub struct NewHistory {
    pub origin: Origin,
    pub connection_id: Option<String>,
    pub sql: String,
    pub started_at: i64,
    pub duration_ms: i64,
    pub rows: Option<i64>,
    pub status: Option<RunStatus>,
    pub error: Option<String>,
    pub output_handle: Option<String>,
    pub result_id: Option<String>,
    /// See [`HistoryEntry::group_id`].
    pub group_id: Option<String>,
    /// See [`HistoryEntry::group_join`].
    pub group_join: bool,
    /// The engine's run (job) id, and the statement's index in it.
    pub run_id: Option<String>,
    pub stmt_index: Option<i64>,
    /// The statement's trace (the engine's `QueryTrace` as JSON: numbers and
    /// codes, no SQL or error text); `None` when tracing is off.
    pub trace_json: Option<String>,
    /// The assistant's (or MCP client's) trace step that ran it.
    pub ai_step: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct HistoryQuery {
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    /// Return entries with `id < before` (pagination).
    #[serde(default)]
    #[ts(as = "Option<f64>")]
    pub before: Option<i64>,
    /// Leave out statements run by the assistant (AI panel and MCP clients).
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub exclude_ai: bool,
    /// Only entries that ended like this.
    #[serde(default)]
    #[ts(optional)]
    pub status: Option<RunStatus>,
    /// Only entries run from here (the editor, the assistant, MCP, a job…).
    #[serde(default)]
    #[ts(optional)]
    pub origin: Option<Origin>,
    /// Only entries that took longer than this (ms).
    #[serde(default)]
    #[ts(as = "Option<f64>", optional)]
    pub slower_than_ms: Option<i64>,
    /// Only entries whose trace says this part took longest (traced ones).
    #[serde(default)]
    #[ts(optional)]
    pub took_longest: Option<SlowPart>,
}

/// Where a statement's time went, as History's filter groups its trace's phases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum SlowPart {
    /// Getting the session (connecting, signing in).
    Session,
    /// On the server.
    Server,
    /// The rows coming (first rows, fetching, finishing).
    Download,
}

impl SlowPart {
    fn as_str(self) -> &'static str {
        match self {
            SlowPart::Session => "session",
            SlowPart::Server => "server",
            SlowPart::Download => "download",
        }
    }
}

/// Search words of a history search: whitespace-separated, `"…"` keeps a
/// phrase together; at most 8.
pub fn history_terms(search: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = search.trim();
    while !rest.is_empty() && out.len() < 8 {
        if let Some(q) = rest.strip_prefix('"') {
            let (phrase, after) = q.split_once('"').unwrap_or((q, ""));
            if !phrase.trim().is_empty() {
                out.push(phrase.to_string());
            }
            rest = after.trim_start();
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            out.push(rest[..end].to_string());
            rest = rest[end..].trim_start();
        }
    }
    out
}

/// What "Clear history" deletes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(tag = "kind", content = "days", rename_all = "snake_case")]
pub enum HistoryClear {
    /// Everything.
    All,
    /// Statements run by the AI assistant and MCP clients.
    Ai,
    /// Entries older than this many days (keeps the recent ones).
    OlderThanDays(u32),
}

/// Setting: delete history older than this many days (0 = keep it all).
pub const HISTORY_RETENTION_SETTING: &str = "history_retention_days";
pub const HISTORY_RETENTION_DEFAULT_DAYS: u32 = 30;
/// Setting: delete AI conversations idle for longer than this many days (0 = keep them).
pub const AI_HISTORY_RETENTION_SETTING: &str = "ai_history_retention_days";

/// Maximum history rows kept; older rows are pruned on insert.
pub const HISTORY_LIMIT: i64 = 5000;

/// Columns a history row is read from, for [`history_row`]; `h` is
/// `query_history`, `c` the `connections` it is LEFT JOINed with.
pub(crate) const HISTORY_COLUMNS: &str = "h.id, h.connection_id, c.name, h.sql, h.started_at, h.duration_ms, h.rows, h.status, h.error, h.origin, h.output_handle, h.result_id, h.group_id, h.group_join";

pub(crate) fn history_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        origin: Origin::parse(&r.get::<_, String>(9)?),
        id: r.get(0)?,
        connection_id: r.get(1)?,
        connection_name: r.get(2)?,
        sql: r.get(3)?,
        started_at: r.get(4)?,
        duration_ms: r.get(5)?,
        rows: r.get(6)?,
        status: RunStatus::parse(&r.get::<_, String>(7)?),
        error: r.get(8)?,
        output_handle: r.get(10)?,
        result_id: r.get(11)?,
        group_id: r.get(12)?,
        group_join: r.get::<_, i64>(13)? != 0,
    })
}

impl Workspace {
    // ---------------------------------------------------------------- history

    pub fn add_history(&self, mut h: NewHistory) -> Result<i64> {
        // Passwords and keys in the SQL (`CREATE USER … IDENTIFIED BY …`) are not kept.
        // The same redaction as the AI audit log: connection strings and
        // `name=value` secrets too (`ATTACH 'host=h password=…'`, `MASTER_PASSWORD=…`).
        h.sql = databrain_connector_core::sql::redact_text(&h.sql);
        h.error = h.error.map(|e| databrain_connector_core::sql::redact_text(&e));
        let c = self.conn.lock();
        c.execute(
            "INSERT INTO query_history (connection_id, sql, started_at, duration_ms, rows, status, error, origin, output_handle, result_id, group_id, group_join, run_id, stmt_index, trace_json, ai_step) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                h.connection_id,
                h.sql,
                h.started_at,
                h.duration_ms,
                h.rows,
                h.status.unwrap_or(RunStatus::Success).as_str(),
                h.error,
                h.origin.as_str(),
                h.output_handle,
                h.result_id,
                h.group_id,
                h.group_join && h.group_id.is_some(),
                h.run_id,
                h.stmt_index,
                h.trace_json,
                h.ai_step,
            ],
        )?;
        let id = c.last_insert_rowid();
        c.execute("DELETE FROM query_history WHERE id <= ?1 - ?2", params![id, HISTORY_LIMIT])?;
        Ok(id)
    }

    /// History entry `id`.
    pub fn history_entry(&self, id: i64) -> Result<Option<HistoryEntry>> {
        let c = self.conn.lock();
        Ok(c.query_row(
            &format!("SELECT {HISTORY_COLUMNS} FROM query_history h LEFT JOIN connections c ON c.id = h.connection_id WHERE h.id = ?1"),
            [id],
            history_row,
        )
        .optional()?)
    }

    /// History entry `id`'s trace (JSON), when it has one. Never read by
    /// [`Self::list_history`]: a list doesn't carry every entry's trace.
    pub fn history_trace(&self, id: i64) -> Result<Option<String>> {
        let c = self.conn.lock();
        let t = c.query_row("SELECT trace_json FROM query_history WHERE id = ?1", [id], |r| r.get::<_, Option<String>>(0)).optional()?;
        Ok(t.flatten())
    }

    pub fn list_history(&self, q: &HistoryQuery) -> Result<Vec<HistoryEntry>> {
        let c = self.conn.lock();
        let limit = q.limit.unwrap_or(200).min(1000) as i64;
        // Every word must appear, in any order, in the SQL, the error or the
        // connection's name (not case-sensitive for ASCII).
        let terms: Vec<String> = history_terms(q.search.as_deref().unwrap_or(""))
            .into_iter()
            .map(|s| format!("%{}%", s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")))
            .collect();
        let mut sql = format!(
            "SELECT {HISTORY_COLUMNS} \
             FROM query_history h LEFT JOIN connections c ON c.id = h.connection_id \
             WHERE (?1 IS NULL OR h.connection_id = ?1 \
                    OR h.group_id IN (SELECT g.group_id FROM query_history g WHERE g.connection_id = ?1 AND g.group_id IS NOT NULL)) \
               AND (?2 IS NULL OR h.id < ?2) \
               AND (?4 = 0 OR h.origin NOT IN ('ai', 'mcp')) \
               AND (?5 IS NULL OR h.status = ?5)",
        );
        let mut values: Vec<Box<dyn rusqlite::ToSql>> =
            vec![Box::new(q.connection_id.clone()), Box::new(q.before), Box::new(limit), Box::new(q.exclude_ai), Box::new(q.status.map(RunStatus::as_str))];
        // The trace filters only when set: their clauses cost the plain list
        // (the panel opening) a quarter of its time otherwise.
        let mut param = |sql: &mut String, clause: &str, v: Box<dyn rusqlite::ToSql>| {
            values.push(v);
            sql.push_str(&clause.replace("?N", &format!("?{}", values.len())));
        };
        if let Some(o) = q.origin {
            param(&mut sql, " AND h.origin = ?N", Box::new(o.as_str()));
        }
        if let Some(ms) = q.slower_than_ms {
            param(&mut sql, " AND h.duration_ms > ?N", Box::new(ms));
        }
        if let Some(part) = q.took_longest {
            // The trace's phases in History's three parts; a combined
            // statement's parts and join, and a stop, are parts of their own.
            param(
                &mut sql,
                " AND h.trace_json IS NOT NULL AND ( \
                    SELECT CASE json_extract(p.value, '$.phase') \
                             WHEN 'begin' THEN 'session' \
                             WHEN 'submit' THEN 'server' \
                             WHEN 'first_row' THEN 'download' WHEN 'fetch' THEN 'download' WHEN 'finish' THEN 'download' \
                             ELSE json_extract(p.value, '$.phase') END AS part \
                    FROM json_each(h.trace_json, '$.phases') p \
                    GROUP BY part ORDER BY SUM(json_extract(p.value, '$.us')) DESC LIMIT 1) = ?N",
                Box::new(part.as_str()),
            );
        }
        for t in terms {
            param(&mut sql, " AND (h.sql LIKE ?N ESCAPE '\\' OR h.error LIKE ?N ESCAPE '\\' OR c.name LIKE ?N ESCAPE '\\')", Box::new(t));
        }
        sql.push_str(" ORDER BY h.id DESC LIMIT ?3");
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values.iter().map(|v| v.as_ref())), history_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Every entry of these groups (a combined statement's join and its
    /// parts), oldest first: what History folds under a join when a page
    /// holds only some of them. At most 100 groups.
    pub fn history_groups(&self, group_ids: &[String]) -> Result<Vec<HistoryEntry>> {
        let ids: Vec<&String> = group_ids.iter().take(100).collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let c = self.conn.lock();
        let marks = (1..=ids.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ");
        let mut stmt = c.prepare(&format!(
            "SELECT {HISTORY_COLUMNS} FROM query_history h LEFT JOIN connections c ON c.id = h.connection_id WHERE h.group_id IN ({marks}) ORDER BY h.id"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(ids), history_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The latest `limit` entries on `connection_id` whose SQL contains
    /// `text` (not case-sensitive for ASCII; the SQL only, not the error or
    /// the connection's name, as [`Workspace::list_history`] searches).
    pub fn history_mentioning(&self, connection_id: &str, text: &str, limit: u32) -> Result<Vec<HistoryEntry>> {
        let c = self.conn.lock();
        let like = format!("%{}%", text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let mut stmt = c.prepare(&format!(
            "SELECT {HISTORY_COLUMNS} FROM query_history h LEFT JOIN connections c ON c.id = h.connection_id \
             WHERE h.connection_id = ?1 AND h.sql LIKE ?2 ESCAPE '\\' ORDER BY h.id DESC LIMIT ?3"
        ))?;
        let rows = stmt.query_map(params![connection_id, like, limit.min(5000)], history_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Delete a combined statement's join and its parts; returns their
    /// result ids (to drop the results too).
    pub fn delete_history_group(&self, group_id: &str) -> Result<Vec<String>> {
        let c = self.conn.lock();
        let ids: Vec<String> = c
            .prepare("SELECT result_id FROM query_history WHERE group_id = ?1 AND result_id IS NOT NULL")?
            .query_map(params![group_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        c.execute("DELETE FROM query_history WHERE group_id = ?1", params![group_id])?;
        Ok(ids)
    }

    /// Delete one history entry; returns its result id (to drop the result too).
    pub fn delete_history_entry(&self, id: i64) -> Result<Option<String>> {
        let c = self.conn.lock();
        let rid: Option<Option<String>> = c.query_row("SELECT result_id FROM query_history WHERE id = ?1", params![id], |r| r.get(0)).optional()?;
        c.execute("DELETE FROM query_history WHERE id = ?1", params![id])?;
        Ok(rid.flatten())
    }

    /// Days of history kept (Settings → Queries); `None` = keep it all.
    pub fn history_retention_days(&self) -> Option<u32> {
        match self.get_setting(HISTORY_RETENTION_SETTING).ok().flatten() {
            None => Some(HISTORY_RETENTION_DEFAULT_DAYS),
            Some(v) => v.as_u64().map(|d| d as u32).filter(|d| *d > 0),
        }
    }

    /// Apply the retention setting; returns entries deleted and their result ids.
    pub fn prune_history(&self) -> Result<(usize, Vec<String>)> {
        match self.history_retention_days() {
            Some(days) => self.clear_history_results(HistoryClear::OlderThanDays(days)),
            None => Ok((0, vec![])),
        }
    }

    pub fn clear_history(&self) -> Result<()> {
        self.clear_history_by(HistoryClear::All).map(|_| ())
    }

    /// Delete part of the history; returns how many entries went.
    pub fn clear_history_by(&self, what: HistoryClear) -> Result<usize> {
        Ok(self.clear_history_results(what)?.0)
    }

    /// Like [`Self::clear_history_by`], also returning the result ids of the
    /// deleted entries (their outputs are dropped too).
    pub fn clear_history_results(&self, what: HistoryClear) -> Result<(usize, Vec<String>)> {
        let c = self.conn.lock();
        let (cond, cutoff) = match what {
            HistoryClear::All => ("1 = 1", 0),
            HistoryClear::Ai => ("origin IN ('ai', 'mcp')", 0),
            HistoryClear::OlderThanDays(days) => ("started_at < ?1", now_ms() - days as i64 * 86_400_000),
        };
        let uses_cutoff = matches!(what, HistoryClear::OlderThanDays(_));
        let sel = format!("SELECT result_id FROM query_history WHERE {cond} AND result_id IS NOT NULL");
        let mut stmt = c.prepare(&sel)?;
        let ids: Vec<String> = if uses_cutoff {
            stmt.query_map(params![cutoff], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        } else {
            stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        drop(stmt);
        let del = format!("DELETE FROM query_history WHERE {cond}");
        let n = if uses_cutoff { c.execute(&del, params![cutoff])? } else { c.execute(&del, [])? };
        Ok((n, ids))
    }
}

#[cfg(test)]
mod mentioning_tests {
    use super::*;

    /// The table explorer's Usage reads the entries whose SQL contains a
    /// name: the SQL only (not the error or the connection's name), on that
    /// connection, `%` and `_` taken literally, newest first.
    #[test]
    fn history_mentioning_reads_the_sql_only() {
        let ws = Workspace::open_in_memory().unwrap();
        let add = |conn: &str, sql: &str, error: Option<&str>| {
            ws.add_history(NewHistory {
                origin: Origin::User,
                connection_id: Some(conn.into()),
                sql: sql.into(),
                started_at: 1,
                duration_ms: 1,
                rows: None,
                status: Some(if error.is_some() { RunStatus::Error } else { RunStatus::Success }),
                error: error.map(str::to_string),
                output_handle: None,
                result_id: None,
                group_id: None,
                group_join: false,
                ..Default::default()
            })
            .unwrap()
        };
        add("a", "select * from orders", None);
        add("a", "select 1", Some("relation orders does not exist"));
        add("b", "select * from orders", None);
        add("a", "select * from order_s", None);
        add("a", "select * from orderXs", None);
        let got: Vec<String> = ws.history_mentioning("a", "orders", 10).unwrap().into_iter().map(|h| h.sql).collect();
        assert_eq!(got, vec!["select * from orders"]);
        let got: Vec<String> = ws.history_mentioning("a", "order_s", 10).unwrap().into_iter().map(|h| h.sql).collect();
        assert_eq!(got, vec!["select * from order_s"], "_ is literal");
    }
}
