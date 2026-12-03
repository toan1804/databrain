//! Queries running now, in every DataBrain process on this workspace
//! (docs/design/running-queries.md). Each process keeps its runs in memory
//! (its query engine) and publishes the ones that run for a while to
//! `running_queries`, so the others can list them and ask them to stop.

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::{Origin, Result, SessionRole, Workspace};

/// SQL kept in a record, at most (characters).
pub const RUNNING_SQL_CHARS: usize = 4_000;
/// A published row older than this (ms since its process last wrote it) is
/// not listed: its process is gone (one that ends removes its rows), or
/// asleep (it writes them again when it wakes).
pub const RUNNING_FRESH_MS: i64 = 10_000;
/// A published row older than this is deleted by the next process that
/// publishes (its process died without removing it).
pub const RUNNING_STALE_MS: i64 = 60_000;

/// Where a running query comes from, read from its run key and origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunPlace {
    /// A query tab (the UI has its title).
    Tab {
        tab: String,
    },
    Notebook {
        notebook: String,
        cell: String,
    },
    Dashboard {
        dashboard: String,
        chart: String,
    },
    /// The table explorer of a table tab.
    Explorer {
        tab: String,
    },
    /// An assistant chat in the app.
    Assistant {
        chat: String,
    },
    /// The MCP server.
    Mcp,
    /// `dbr -i` in a terminal.
    Terminal,
    /// A job step (its query, or its export).
    JobStep {
        job: String,
        node: String,
    },
    /// DataBrain's own work (compare, dry run, test data…).
    Other,
}

impl RunPlace {
    /// The place of a run on key `run_key` started by `origin`. Keys and
    /// origins overlap (a job step whose SQL the assistant wrote has origin
    /// `ai`; explorer and terminal keys read as tabs'), so they are read in
    /// this order.
    pub fn of(run_key: &str, origin: Origin) -> RunPlace {
        let role = SessionRole::parse(run_key);
        let step = |r: &SessionRole| match r {
            SessionRole::JobStep { job, node } => Some(RunPlace::JobStep { job: job.clone(), node: node.clone() }),
            _ => None,
        };
        if let Some(p) = step(&role) {
            return p;
        }
        if let SessionRole::Export(id) = &role
            && let Some(p) = step(&SessionRole::parse(id))
        {
            return p;
        }
        if let SessionRole::Ai { chat, .. } = &role {
            return if chat == "mcp" { RunPlace::Mcp } else { RunPlace::Assistant { chat: chat.clone() } };
        }
        match origin {
            Origin::Cli => return RunPlace::Terminal,
            Origin::Explorer => return RunPlace::Explorer { tab: run_key.split('#').next().unwrap_or(run_key).to_string() },
            _ => {}
        }
        match role {
            SessionRole::Notebook { notebook, cell: Some(cell) } => RunPlace::Notebook { notebook, cell },
            SessionRole::Tab(key) => match key.strip_prefix("dash:").and_then(|r| r.split_once(':')) {
                Some((dashboard, chart)) => RunPlace::Dashboard { dashboard: dashboard.to_string(), chart: chart.to_string() },
                None => RunPlace::Tab { tab: key },
            },
            _ => RunPlace::Other,
        }
    }
}

/// A query running now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct RunningQuery {
    /// The run's id (the engine's job id).
    pub id: String,
    /// The process running it: `{kind}:{pid}:{8 hex}`, `kind` one of `app`,
    /// `mcp`, `cli` (`dbr -i`), `jobs` (the background runner).
    pub owner: String,
    pub origin: Origin,
    /// Its run key (a tab's id, `nb:{id}:{cell}`, `ai:{chat}`…).
    pub run_key: String,
    pub place: RunPlace,
    pub connection_id: String,
    /// The running statement's place in the run (1-based), and how many it has.
    pub statement: u32,
    pub statements: u32,
    /// That statement's SQL, without passwords and keys, cut at
    /// [`RUNNING_SQL_CHARS`] (`sql_cut`).
    pub sql: String,
    pub sql_cut: bool,
    #[ts(as = "f64")]
    pub started_at: i64,
    /// Asked to stop, not ended yet.
    pub stopping: bool,
    /// Where the running statement is: `connecting`, `on_server`,
    /// `downloading` (the server is done, the result comes), `fetching`.
    #[serde(default)]
    #[ts(optional)]
    pub phase: Option<String>,
}

/// `sql` as a record keeps it: without passwords and keys (as history),
/// cut at [`RUNNING_SQL_CHARS`]; whether it was cut.
pub fn running_sql(sql: &str) -> (String, bool) {
    let red = databrain_connector_core::sql::redact_text(sql);
    match red.char_indices().nth(RUNNING_SQL_CHARS) {
        Some((at, _)) => (red[..at].to_string(), true),
        None => (red, false),
    }
}

/// How long a publish waits for another process's write before it gives up
/// (it is tried again on the next one).
pub const PUBLISH_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

fn publish(c: &mut rusqlite::Connection, owner: &str, live: &[RunningQuery], now: i64) -> Result<Vec<(String, String)>> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    {
        let mut up = tx.prepare_cached(
            "INSERT INTO running_queries (id, owner, origin, run_key, connection_id, statement, statements, sql, sql_cut, started_at, heartbeat_at, stop_asked_at, phase) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
             ON CONFLICT(id) DO UPDATE SET statement = excluded.statement, statements = excluded.statements, sql = excluded.sql, sql_cut = excluded.sql_cut, phase = excluded.phase, \
             heartbeat_at = excluded.heartbeat_at, stop_asked_at = coalesce(running_queries.stop_asked_at, excluded.stop_asked_at)",
        )?;
        for r in live {
            let stopping = r.stopping.then_some(now);
            up.execute(params![
                r.id,
                owner,
                r.origin.as_str(),
                r.run_key,
                r.connection_id,
                r.statement,
                r.statements,
                r.sql,
                r.sql_cut,
                r.started_at,
                now,
                stopping,
                r.phase
            ])?;
        }
    }
    let mine: Vec<String> =
        tx.prepare("SELECT id FROM running_queries WHERE owner = ?1")?.query_map([owner], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for id in mine.iter().filter(|id| !live.iter().any(|r| &r.id == *id)) {
        tx.execute("DELETE FROM running_queries WHERE id = ?1", [id])?;
    }
    // Asked by another process (with its reason): this process stops it.
    let stops: Vec<(String, String)> = tx
        .prepare("SELECT id, stop_reason FROM running_queries WHERE owner = ?1 AND stop_asked_at IS NOT NULL AND stop_reason IS NOT NULL")?
        .query_map([owner], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    tx.execute("DELETE FROM running_queries WHERE heartbeat_at < ?1", [now - RUNNING_STALE_MS])?;
    tx.commit()?;
    Ok(stops)
}

fn running_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RunningQuery> {
    let origin = Origin::parse(&r.get::<_, String>(2)?);
    let run_key: String = r.get(3)?;
    Ok(RunningQuery {
        id: r.get(0)?,
        owner: r.get(1)?,
        origin,
        place: RunPlace::of(&run_key, origin),
        run_key,
        connection_id: r.get(4)?,
        statement: r.get(5)?,
        statements: r.get(6)?,
        sql: r.get(7)?,
        sql_cut: r.get(8)?,
        started_at: r.get(9)?,
        stopping: r.get::<_, Option<i64>>(10)?.is_some(),
        phase: r.get(11)?,
    })
}

impl Workspace {
    /// Publish `owner`'s runs `live` at `now`, in one transaction: upsert
    /// them (a row deleted meanwhile comes back; one stopping here shows so
    /// to the others), delete `owner`'s rows whose run ended, read the
    /// stops another process asked for its runs (returned as (run id,
    /// reason); a row stays asked until its run ends, so the others show it
    /// stopping), and delete any process's rows not written for
    /// [`RUNNING_STALE_MS`]. With no runs it removes `owner`'s rows (a
    /// process that ends).
    ///
    /// It waits at most [`PUBLISH_WAIT`] for another process's write: this
    /// process's other workspace work (history) waits on the same connection.
    pub fn running_publish(&self, owner: &str, live: &[RunningQuery], now: i64) -> Result<Vec<(String, String)>> {
        let mut c = self.conn.lock();
        c.busy_timeout(PUBLISH_WAIT)?;
        let done = publish(&mut c, owner, live, now);
        c.busy_timeout(crate::BUSY_TIMEOUT)?;
        done
    }

    /// Remove `owner`'s rows (its process is ending), waiting for another
    /// process's write as long as any workspace write does.
    pub fn running_unpublish(&self, owner: &str, now: i64) -> Result<()> {
        publish(&mut self.conn.lock(), owner, &[], now).map(|_| ())
    }

    /// The runs other processes than `owner` published, written in the
    /// last [`RUNNING_FRESH_MS`], oldest first.
    pub fn running_others(&self, owner: &str, now: i64) -> Result<Vec<RunningQuery>> {
        let c = self.conn.lock();
        let mut stmt = c.prepare_cached(
            "SELECT id, owner, origin, run_key, connection_id, statement, statements, sql, sql_cut, started_at, stop_asked_at, phase \
             FROM running_queries WHERE owner <> ?1 AND heartbeat_at >= ?2 ORDER BY started_at, id",
        )?;
        let rows = stmt.query_map(params![owner, now - RUNNING_FRESH_MS], running_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Ask the process running `id` to stop it for `reason`: its next
    /// publish reads it. False when no process published it.
    pub fn running_ask_stop(&self, id: &str, reason: &str, now: i64) -> Result<bool> {
        let n = self.conn.lock().execute("UPDATE running_queries SET stop_asked_at = ?2, stop_reason = ?3 WHERE id = ?1", params![id, now, reason])?;
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: &str, started_at: i64) -> RunningQuery {
        RunningQuery {
            id: id.into(),
            owner: String::new(),
            origin: Origin::Mcp,
            run_key: "ai:mcp".into(),
            place: RunPlace::Mcp,
            connection_id: "c".into(),
            statement: 1,
            statements: 2,
            sql: "select 1".into(),
            sql_cut: false,
            started_at,
            stopping: false,
            phase: None,
        }
    }

    #[test]
    fn places_read_from_keys_and_origins() {
        let p = |k: &str, o: Origin| RunPlace::of(k, o);
        assert_eq!(p("tab-1", Origin::User), RunPlace::Tab { tab: "tab-1".into() });
        assert_eq!(p("nb:n1:c2", Origin::User), RunPlace::Notebook { notebook: "n1".into(), cell: "c2".into() });
        assert_eq!(p("dash:d1:ch2", Origin::User), RunPlace::Dashboard { dashboard: "d1".into(), chart: "ch2".into() });
        assert_eq!(p("tab-9#profile", Origin::Explorer), RunPlace::Explorer { tab: "tab-9".into() });
        assert_eq!(p("ai:chat-1", Origin::Ai), RunPlace::Assistant { chat: "chat-1".into() });
        assert_eq!(p("ai-outputs:mcp", Origin::Mcp), RunPlace::Mcp);
        assert_eq!(p("ai-sample:mcp", Origin::Mcp), RunPlace::Mcp);
        assert_eq!(p("cli:1234", Origin::Cli), RunPlace::Terminal);
        // A job step whose SQL the assistant wrote: a job step, not the assistant's.
        assert_eq!(p("job:j1:n1", Origin::Ai), RunPlace::JobStep { job: "j1".into(), node: "n1".into() });
        assert_eq!(p("__export__:job:j1:n2", Origin::Job), RunPlace::JobStep { job: "j1".into(), node: "n2".into() });
        assert_eq!(p("dryrun:x", Origin::Job), RunPlace::Other);
    }

    #[test]
    fn sql_is_redacted_then_cut() {
        let (s, cut) = running_sql("CREATE USER bob IDENTIFIED BY 'hunter2'");
        assert!(!s.contains("hunter2") && !cut, "{s}");
        let long = format!("select '{}'", "é".repeat(RUNNING_SQL_CHARS));
        let (s, cut) = running_sql(&long);
        assert!(cut && s.chars().count() == RUNNING_SQL_CHARS);
    }

    #[test]
    fn publish_list_stop_and_forget() {
        let ws = Workspace::open_in_memory().unwrap();
        assert!(ws.running_publish("app:1:a", &[run("r1", 10)], 1_000).unwrap().is_empty());
        // Another process sees it; its own process doesn't list its rows.
        assert_eq!(ws.running_others("mcp:2:b", 1_000).unwrap().iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["r1"]);
        assert!(ws.running_others("app:1:a", 1_000).unwrap().is_empty());
        // A stop is asked, read once with its reason, and the row shows it until then.
        assert!(ws.running_ask_stop("r1", "Stopped by the user", 1_100).unwrap());
        assert!(ws.running_others("mcp:2:b", 1_100).unwrap()[0].stopping);
        assert_eq!(ws.running_publish("app:1:a", &[run("r1", 10)], 2_000).unwrap(), vec![("r1".to_string(), "Stopped by the user".to_string())]);
        // Still asked (the others show it stopping) until its run ends.
        assert_eq!(ws.running_publish("app:1:a", &[run("r1", 10)], 3_000).unwrap().len(), 1);
        assert!(ws.running_others("mcp:2:b", 3_000).unwrap()[0].stopping);
        // Gone from its process: removed.
        ws.running_publish("app:1:a", &[], 4_000).unwrap();
        assert!(ws.running_others("mcp:2:b", 4_000).unwrap().is_empty());
        // A run stopping in its own process shows so to the others, and isn't
        // read back as a stop asked.
        let mut own = run("r2", 10);
        own.stopping = true;
        assert!(ws.running_publish("app:1:a", &[own], 4_100).unwrap().is_empty());
        assert!(ws.running_others("mcp:2:b", 4_100).unwrap()[0].stopping);
        ws.running_publish("app:1:a", &[], 4_200).unwrap();
        // A missing run can't be asked to stop.
        assert!(!ws.running_ask_stop("r1", "x", 4_000).unwrap());
    }

    #[test]
    fn a_deleted_row_comes_back_and_a_dead_process_goes() {
        let ws = Workspace::open_in_memory().unwrap();
        ws.running_publish("mcp:2:b", &[run("old", 0)], 0).unwrap();
        // Not written for over 30 s: not listed, still kept.
        assert!(ws.running_others("app:1:a", RUNNING_FRESH_MS + 1).unwrap().is_empty());
        // Its process wakes up (a laptop's lid): listed again.
        ws.running_publish("mcp:2:b", &[run("old", 0)], RUNNING_FRESH_MS + 2).unwrap();
        assert_eq!(ws.running_others("app:1:a", RUNNING_FRESH_MS + 2).unwrap().len(), 1);
        // Another process publishes over a minute later: the dead one's row goes.
        ws.running_publish("app:1:a", &[run("new", 1)], RUNNING_FRESH_MS + 3 + RUNNING_STALE_MS).unwrap();
        assert!(ws.running_others("app:1:a", RUNNING_FRESH_MS + 3 + RUNNING_STALE_MS).unwrap().is_empty());
        assert_eq!(ws.running_others("x", RUNNING_FRESH_MS + 3 + RUNNING_STALE_MS).unwrap().iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["new"]);
        // And a row deleted while it runs comes back on the next publish.
        ws.conn.lock().execute("DELETE FROM running_queries", []).unwrap();
        ws.running_publish("app:1:a", &[run("new", 1)], RUNNING_FRESH_MS + 4 + RUNNING_STALE_MS).unwrap();
        assert_eq!(ws.running_others("x", RUNNING_FRESH_MS + 4 + RUNNING_STALE_MS).unwrap().len(), 1);
    }
}
