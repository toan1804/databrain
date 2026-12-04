//! "Server details" (docs/design/ai-and-query-trace.md §4.3): what the
//! server itself recorded about one finished run, read only when the user
//! clicks, on the connection's metadata session. The SQL here is fixed
//! text per database; the run's ids are checked to be ids (digits, or a
//! query id's characters) and its text goes in as a quoted literal, so
//! nothing the user wrote becomes SQL. It reads statistics only: the
//! user's query never runs again.

use serde::{Deserialize, Serialize};

use crate::sql::quote_string;
use crate::*;

/// The run to find on the server.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct RunRef {
    /// The server's id for the run (`ServerReport::query_id`).
    pub query_id: Option<String>,
    /// The session's id on the server (a pid, thread id, SPID or SID).
    pub session_id: Option<String>,
    /// The statement as it ran (matched as text where there is no id).
    pub sql: String,
    /// When it started (Unix ms) and how long it took.
    #[ts(as = "f64")]
    pub started_at_ms: i64,
    #[ts(as = "f64")]
    pub duration_ms: i64,
    /// The signed-in user, named in a grant statement for a DBA.
    pub user: Option<String>,
    /// A Postgres connection to Redshift.
    #[serde(default)]
    pub redshift: bool,
    /// The user agreed to what reading it costs (Snowflake: resuming the
    /// warehouse).
    #[serde(default)]
    pub confirmed: bool,
}

/// One figure the server reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct DetailItem {
    pub label: String,
    pub value: String,
}

/// What Server details found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerDetails {
    /// The server's figures, from `source` (`pg_stat_statements`…);
    /// `note`: what they cover (all runs of the text, the last run…).
    Found { source: String, items: Vec<DetailItem>, note: Option<String> },
    /// The server has no record of it (yet, or no longer): why.
    NotFound { message: String },
    /// A privilege, an extension or a setting is missing: which, and the
    /// statement a DBA runs to give it.
    Missing { message: String, grant: Option<String> },
    /// This database keeps nothing to read.
    Unsupported { reason: String },
    /// Reading it costs something: asked first.
    Confirm { message: String },
}

impl ServerDetails {
    fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound { message: message.into() }
    }
    fn missing(message: impl Into<String>, grant: Option<String>) -> Self {
        Self::Missing { message: message.into(), grant }
    }
}

/// Why this database has no Server details, when it has none.
pub fn no_server(kind: ConnectorKind) -> Option<&'static str> {
    match kind {
        ConnectorKind::Duckdb => Some("The time shown is DuckDB's own: it runs inside DataBrain, there is no server to ask."),
        ConnectorKind::Sqlite => Some("The time shown is SQLite's own: it runs inside DataBrain, there is no server to ask."),
        ConnectorKind::Neo4j => Some("Neo4j keeps no record of past queries to read; PROFILE would run the query again."),
        _ => None,
    }
}

/// A session id: digits only.
fn session_id(run: &RunRef) -> Option<&str> {
    run.session_id.as_deref().filter(|s| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit()))
}

/// A query id: letters, digits, `-`, `_`, `.` and `:` only.
fn query_id(run: &RunRef) -> Option<&str> {
    run.query_id
        .as_deref()
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')))
}

/// The user's name in a grant, or a placeholder: as it is where it reads
/// the same unquoted (a plain name; lower case on PostgreSQL), else quoted.
fn user_of(run: &RunRef, kind: ConnectorKind) -> String {
    let Some(u) = run.user.as_deref().filter(|u| !u.is_empty()) else { return "your_user".into() };
    let plain = u.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && u.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && (kind != ConnectorKind::Postgres || !u.chars().any(|c| c.is_ascii_uppercase()));
    if plain { u.to_string() } else { quote_ident(kind, u) }
}

/// The run's start, in Unix seconds, a minute early (clocks differ).
fn since_secs(run: &RunRef) -> i64 {
    (run.started_at_ms / 1000 - 60).max(0)
}

/// The first `n` characters of `s`.
fn prefix(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

/// The major version in a server's version text (`PostgreSQL 16.2…` → 16,
/// `Microsoft SQL Server 2022…` → 2022).
fn major(version: &str, after: &str) -> Option<u32> {
    let i = version.find(after)? + after.len();
    version[i..].trim_start().split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// How a check's first row may end it (a setting off).
pub type Judge = fn(&[Option<String>], &RunRef) -> Option<ServerDetails>;

/// What to read: a check first (its SQL and how its answer may end it),
/// then the query whose first row is the details.
pub struct Plan {
    pub check: Option<(String, Judge)>,
    pub sql: String,
    pub source: &'static str,
    pub note: Option<&'static str>,
    pub not_found: String,
}

/// The fixed SQL for `kind` (`version`: the server's version text), or
/// why there is nothing to read.
pub fn plan(kind: ConnectorKind, run: &RunRef, version: &str) -> std::result::Result<Plan, ServerDetails> {
    if let Some(r) = no_server(kind) {
        return Err(ServerDetails::Unsupported { reason: r.into() });
    }
    let since = since_secs(run);
    Ok(match kind {
        ConnectorKind::Postgres if run.redshift => {
            // SYS_QUERY_HISTORY.QUERY_TEXT: the first 4,000 characters.
            let lit = quote_literal_pg(prefix(run.sql.trim(), 4000));
            let by = match session_id(run) {
                Some(pid) => format!("session_id = {pid} AND query_text = {lit}"),
                None => format!("user_id = current_user_id AND query_text = {lit}"),
            };
            Plan {
                check: None,
                sql: format!(
                    "SELECT query_id AS \"Query id\", status AS \"Status\", queue_time / 1000 AS \"Queued (ms)\", compile_time / 1000 AS \"Compile (ms)\", \
                     execution_time / 1000 AS \"Execution (ms)\", elapsed_time / 1000 AS \"Elapsed (ms)\", returned_rows AS \"Rows returned\", returned_bytes AS \"Bytes returned\" \
                     FROM sys_query_history WHERE {by} AND start_time >= TIMESTAMP 'epoch' + {since} * INTERVAL '1 second' \
                     ORDER BY ABS(DATEDIFF(ms, start_time, TIMESTAMP 'epoch' + {} * INTERVAL '1 millisecond')) LIMIT 1",
                    run.started_at_ms
                ),
                source: "SYS_QUERY_HISTORY",
                note: None,
                not_found: "Not in SYS_QUERY_HISTORY: your user sees only its own queries there, and Redshift keeps a week of them.".into(),
            }
        }
        ConnectorKind::Postgres => {
            let v = major(version, "PostgreSQL").unwrap_or(16);
            let lit = quote_literal_pg(&run.sql);
            let mean = if v >= 13 { "mean_exec_time" } else { "mean_time" };
            let total = if v >= 13 { "total_exec_time" } else { "total_time" };
            // PG 14+: the query id of the session whose last query is this
            // text (read from the catalog session: the user's is left as it
            // is), that session first when its pid is known.
            let by_id = if v >= 14 {
                let first = session_id(run).map(|pid| format!("(a.pid = {pid}) DESC, ")).unwrap_or_default();
                format!(
                    "s.queryid = (SELECT a.query_id FROM pg_stat_activity a WHERE a.query = {lit} AND a.pid <> pg_backend_pid() \
                     AND a.usename = current_user AND a.datname = current_database() ORDER BY {first}a.state_change DESC LIMIT 1) OR "
                )
            } else {
                String::new()
            };
            Plan {
                check: None,
                sql: format!(
                    "SELECT s.calls AS \"Calls\", round(s.{mean}::numeric, 2) AS \"Mean time (ms)\", round(s.{total}::numeric, 2) AS \"Total time (ms)\", \
                     s.rows AS \"Rows\", s.shared_blks_hit AS \"Shared blocks hit\", s.shared_blks_read AS \"Shared blocks read\" \
                     FROM pg_stat_statements s WHERE ({by_id}s.query = {lit}) \
                     AND s.dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) AND s.userid = (SELECT oid FROM pg_roles WHERE rolname = current_user) \
                     ORDER BY s.calls DESC LIMIT 1"
                ),
                source: "pg_stat_statements",
                note: Some("Totals for this query text over every run, not this run alone."),
                not_found: "Not in pg_stat_statements: it keeps a query with its values replaced ($1), so DataBrain finds it by the session that ran it last, and that session has run another since.".into(),
            }
        }
        ConnectorKind::Mysql => {
            let lit = quote_string(&run.sql, kind);
            let thread = session_id(run).map(|t| format!("t.PROCESSLIST_ID = {t} AND ")).unwrap_or_default();
            Plan {
                check: Some((
                    "SELECT @@performance_schema, (SELECT ENABLED FROM performance_schema.setup_consumers WHERE NAME = 'events_statements_history')".into(),
                    performance_schema_off as Judge,
                )),
                // This user's other sessions; the text whole, or as far as
                // the server kept it (performance_schema_max_sql_text_length,
                // 1,024 by default); the newest run first.
                sql: format!(
                    "SELECT ROUND(h.TIMER_WAIT / 1000000000, 2) AS `Time (ms)`, ROUND(h.LOCK_TIME / 1000000000, 2) AS `Lock time (ms)`, \
                     h.ROWS_EXAMINED AS `Rows examined`, h.ROWS_SENT AS `Rows sent`, h.CREATED_TMP_TABLES AS `Temporary tables`, \
                     h.CREATED_TMP_DISK_TABLES AS `Temporary tables on disk`, IF(h.NO_INDEX_USED = 1, 'yes', 'no') AS `No index used` \
                     FROM performance_schema.events_statements_history h JOIN performance_schema.threads t ON t.THREAD_ID = h.THREAD_ID \
                     WHERE {thread}t.PROCESSLIST_ID <> CONNECTION_ID() AND t.PROCESSLIST_USER = SUBSTRING_INDEX(USER(), '@', 1) \
                     AND (h.SQL_TEXT = {lit} OR (CHAR_LENGTH(h.SQL_TEXT) >= 1024 AND LEFT({lit}, CHAR_LENGTH(h.SQL_TEXT)) = h.SQL_TEXT)) \
                     ORDER BY h.TIMER_START DESC LIMIT 1"
                ),
                source: "performance_schema",
                note: Some("This run, as the server timed it."),
                not_found: "No longer in the server's recent history: it keeps the last 10 statements of each session, while the session is open.".into(),
            }
        }
        ConnectorKind::Mssql => {
            let lit = format!("N{}", quote_literal(&run.sql));
            let first = match session_id(run) {
                Some(spid) => format!(
                    "CASE WHEN qs.sql_handle = (SELECT c.most_recent_sql_handle FROM sys.dm_exec_connections c WHERE c.session_id = {spid}) THEN 0 ELSE 1 END, "
                ),
                None => String::new(),
            };
            Plan {
                check: None,
                sql: format!(
                    "SELECT TOP 1 qs.execution_count AS [Executions], qs.last_elapsed_time / 1000.0 AS [Last run: elapsed (ms)], \
                     qs.last_worker_time / 1000.0 AS [Last run: CPU (ms)], qs.last_logical_reads AS [Last run: logical reads], \
                     qs.last_rows AS [Last run: rows], qs.total_elapsed_time / 1000.0 AS [All runs: elapsed (ms)] \
                     FROM sys.dm_exec_query_stats qs CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) t \
                     WHERE qs.last_execution_time >= DATEADD(minute, DATEDIFF(minute, GETUTCDATE(), GETDATE()), DATEADD(second, {since}, '19700101')) \
                     AND (SUBSTRING(t.text, qs.statement_start_offset / 2 + 1, \
                       (CASE qs.statement_end_offset WHEN -1 THEN DATALENGTH(t.text) ELSE qs.statement_end_offset END - qs.statement_start_offset) / 2 + 1) = {lit} \
                       OR t.text = {lit}) \
                     ORDER BY {first}qs.last_execution_time DESC"
                ),
                source: "sys.dm_exec_query_stats",
                note: Some("The last run of this statement on the server (its plan may have been run by others since)."),
                not_found: "Not in the server's plan cache: it may have been evicted, or SQL Server cached it with its values made parameters (simple parameterization).".into(),
            }
        }
        ConnectorKind::Oracle => {
            // V$SQL.SQL_TEXT holds the first 1,000 characters.
            let lit = quote_literal(prefix(&run.sql, 1000));
            let first = match session_id(run) {
                Some(sid) => format!("CASE WHEN s.sql_id = (SELECT x.prev_sql_id FROM v$session x WHERE x.sid = {sid}) THEN 0 ELSE 1 END, "),
                None => String::new(),
            };
            Plan {
                check: None,
                sql: format!(
                    "SELECT s.executions AS \"Executions\", ROUND(s.elapsed_time / 1000 / GREATEST(s.executions, 1), 1) AS \"Elapsed per run (ms)\", \
                     ROUND(s.cpu_time / 1000 / GREATEST(s.executions, 1), 1) AS \"CPU per run (ms)\", ROUND(s.elapsed_time / 1000, 1) AS \"Elapsed, all runs (ms)\", \
                     s.buffer_gets AS \"Buffer gets\", s.disk_reads AS \"Disk reads\", s.rows_processed AS \"Rows\", s.sql_id AS \"SQL id\" \
                     FROM v$sql s WHERE s.sql_text = {lit} AND s.parsing_user_id = UID ORDER BY {first}s.last_active_time DESC FETCH FIRST 1 ROWS ONLY"
                ),
                source: "V$SQL",
                note: Some("Per run (averaged over every run of this statement) and in total."),
                not_found: "Not in V$SQL: the statement has left the shared pool.".into(),
            }
        }
        ConnectorKind::Clickhouse => {
            let by = match query_id(run) {
                Some(id) => format!("query_id = {}", quote_string(id, kind)),
                None => format!("query = {}", quote_string(&run.sql, kind)),
            };
            Plan {
                check: None,
                sql: format!(
                    "SELECT query_duration_ms AS `Duration (ms)`, read_rows AS `Rows read`, read_bytes AS `Bytes read`, result_rows AS `Rows returned`, \
                     memory_usage AS `Peak memory (bytes)`, if(type = 'QueryFinish', 'finished', 'failed') AS `Status` FROM system.query_log \
                     WHERE {by} AND type IN ('QueryFinish', 'ExceptionWhileProcessing') AND event_date >= toDate(fromUnixTimestamp({since})) AND event_time >= fromUnixTimestamp({since}) \
                     ORDER BY event_time DESC LIMIT 1"
                ),
                source: "system.query_log",
                note: None,
                not_found: "Not in the server's log yet: ClickHouse writes it every few seconds. Try again in a moment.".into(),
            }
        }
        ConnectorKind::Snowflake => {
            let Some(id) = query_id(run) else { return Err(ServerDetails::not_found("Snowflake didn't give this run a query id to look it up by.")) };
            Plan {
                // The warehouse is checked first by the connector (`SHOW WAREHOUSES`).
                check: None,
                sql: format!(
                    "SELECT compilation_time AS \"Compile (ms)\", queued_overload_time + queued_provisioning_time + queued_repair_time AS \"Queued (ms)\", \
                     execution_time AS \"Execution (ms)\", total_elapsed_time AS \"Total (ms)\", bytes_scanned AS \"Bytes scanned\", \
                     partitions_scanned AS \"Partitions scanned\", partitions_total AS \"Partitions total\", rows_produced AS \"Rows\" \
                     FROM TABLE(INFORMATION_SCHEMA.QUERY_HISTORY(END_TIME_RANGE_START => TO_TIMESTAMP_LTZ({since}), RESULT_LIMIT => 10000)) \
                     WHERE query_id = {}",
                    quote_string(id, kind)
                ),
                source: "INFORMATION_SCHEMA.QUERY_HISTORY",
                note: None,
                not_found: "Not in query history yet: Snowflake may take a moment to record it. Try again.".into(),
            }
        }
        _ => return Err(ServerDetails::Unsupported { reason: format!("{} has no Server details in DataBrain yet.", kind.traits().name) }),
    })
}

/// MySQL and MariaDB: `@@performance_schema` off, or its statement
/// history not kept (the `events_statements_history` consumer).
fn performance_schema_off(row: &[Option<String>], _: &RunRef) -> Option<ServerDetails> {
    let on = row.first().and_then(|v| v.as_deref()).is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on"));
    if !on {
        return Some(ServerDetails::missing(
            "performance_schema is off on this server (MariaDB's default), so it keeps no statement statistics.",
            Some("# In the server's config, under [mysqld], then restart the server:\nperformance_schema=ON".into()),
        ));
    }
    let history = row.get(1).and_then(|v| v.as_deref()).is_some_and(|v| v.eq_ignore_ascii_case("yes"));
    (!history).then(|| {
        ServerDetails::missing(
            "performance_schema is on, but it doesn't keep each session's recent statements (the events_statements_history consumer is off).",
            Some("UPDATE performance_schema.setup_consumers SET ENABLED = 'YES' WHERE NAME = 'events_statements_history';\n# To keep it after a restart, under [mysqld]:\nperformance-schema-consumer-events-statements-history=ON".into()),
        )
    })
}

/// A missing privilege, extension or setting, from the server's error to
/// the details query (mapped from the server's own error, never guessed);
/// `None`: shown as the server wrote it.
pub fn refusal(kind: ConnectorKind, e: &ConnectorError, run: &RunRef, version: &str) -> Option<ServerDetails> {
    let code = e.code.as_deref().unwrap_or("");
    let msg = e.message.to_ascii_lowercase();
    let user = user_of(run, kind);
    match kind {
        ConnectorKind::Postgres if run.redshift => (code == "42501" || msg.contains("permission denied"))
            .then(|| ServerDetails::missing("Your user can't read SYS_QUERY_HISTORY.", Some(format!("GRANT ROLE sys:monitor TO {user};")))),
        ConnectorKind::Postgres => {
            if code == "42P01" || msg.contains("pg_stat_statements\" does not exist") {
                Some(ServerDetails::missing(
                    "pg_stat_statements isn't installed on this server, so it keeps no statement statistics.",
                    Some(
                        "-- Add pg_stat_statements to shared_preload_libraries in postgresql.conf, restart, then:\nCREATE EXTENSION pg_stat_statements;".into(),
                    ),
                ))
            } else if msg.contains("shared_preload_libraries") {
                Some(ServerDetails::missing(
                    "pg_stat_statements is installed but not loaded by the server.",
                    Some("-- In postgresql.conf, then restart the server:\nshared_preload_libraries = 'pg_stat_statements'".into()),
                ))
            } else if code == "42501" || msg.contains("permission denied") {
                Some(ServerDetails::missing("Your user can't read pg_stat_statements.", Some(format!("GRANT pg_read_all_stats TO {user};"))))
            } else {
                None
            }
        }
        ConnectorKind::Mysql => (code.starts_with("1142") || code.starts_with("1044") || msg.contains("command denied")).then(|| {
            let name = run.user.as_deref().filter(|u| !u.is_empty()).unwrap_or("your_user");
            ServerDetails::missing(
                "Your user can't read performance_schema.",
                Some(format!("GRANT SELECT ON performance_schema.* TO {}@'%';", quote_string(name, kind))),
            )
        }),
        ConnectorKind::Mssql => {
            (code.starts_with("297 ") || code.starts_with("300 ") || msg.contains("view server state") || msg.contains("view server performance state")).then(
                || {
                    let new = major(version, "SQL Server").is_some_and(|y| y >= 2022);
                    let login = quote_ident(kind, run.user.as_deref().filter(|u| !u.is_empty()).unwrap_or("your_login"));
                    let (what, grant) = if new {
                        ("VIEW SERVER PERFORMANCE STATE", format!("GRANT VIEW SERVER PERFORMANCE STATE TO {login};"))
                    } else {
                        ("VIEW SERVER STATE", format!("GRANT VIEW SERVER STATE TO {login};"))
                    };
                    ServerDetails::missing(format!("Your login can't read query statistics: it needs {what}."), Some(grant))
                },
            )
        }
        ConnectorKind::Oracle => {
            (code.contains("ORA-00942") || e.message.contains("ORA-00942") || code.contains("ORA-01031") || e.message.contains("ORA-01031")).then(|| {
                ServerDetails::missing(
                    "Your user can't read V$SESSION and V$SQL, where Oracle keeps statement statistics.",
                    Some(format!("GRANT SELECT ON V_$SESSION TO {user};\nGRANT SELECT ON V_$SQL TO {user};\n-- or: GRANT SELECT_CATALOG_ROLE TO {user};")),
                )
            })
        }
        ConnectorKind::Clickhouse => (code.starts_with("497") || msg.contains("not enough privileges"))
            .then(|| ServerDetails::missing("Your user can't read system.query_log.", Some(format!("GRANT SELECT ON system.query_log TO {user};")))),
        ConnectorKind::Snowflake => {
            if msg.contains("does not have a current database") || msg.contains("no current database") {
                Some(ServerDetails::missing(
                    "Reading query history needs a current database on this connection (Snowflake's INFORMATION_SCHEMA is per database).",
                    None,
                ))
            } else if msg.contains("no active warehouse") || msg.contains("warehouse") && msg.contains("suspended") {
                Some(ServerDetails::missing("Reading query history needs a running warehouse, and this connection has none.", None))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Server details by the fixed SQL of [`plan`], on session `s` (the
/// connection's metadata session). The default of `Session::server_details`.
pub async fn by_sql<S: Session + ?Sized>(s: &S, run: &RunRef) -> Result<ServerDetails> {
    let kind = s.kind();
    if let Some(r) = no_server(kind) {
        return Ok(ServerDetails::Unsupported { reason: r.into() });
    }
    let version = match kind {
        ConnectorKind::Postgres | ConnectorKind::Mssql => s.server_version().await.unwrap_or_default(),
        _ => String::new(),
    };
    let p = match plan(kind, run, &version) {
        Ok(p) => p,
        Err(d) => return Ok(d),
    };
    let refused = |e: ConnectorError| refusal(kind, &e, run, &version).ok_or(e);
    if let Some((sql, judge)) = &p.check {
        match query_table(s, Statement::internal(sql)).await {
            Ok((_, rows)) => {
                if let Some(d) = judge(rows.first().map(Vec::as_slice).unwrap_or(&[]), run) {
                    return Ok(d);
                }
            }
            Err(e) => return refused(e),
        }
    }
    match query_table(s, Statement::internal(&p.sql)).await {
        Ok((names, rows)) => Ok(match rows.into_iter().next() {
            Some(row) => found(p.source, p.note, names, row),
            None => ServerDetails::NotFound { message: p.not_found },
        }),
        Err(e) => refused(e),
    }
}

/// The details from a row: each column's name is its label; empty ones are left out.
pub fn found(source: &str, note: Option<&str>, names: Vec<String>, row: Vec<Option<String>>) -> ServerDetails {
    let items = names.into_iter().zip(row).filter_map(|(label, v)| v.filter(|v| !v.is_empty()).map(|value| DetailItem { label, value })).collect();
    ServerDetails::Found { source: source.into(), items, note: note.map(str::to_string) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(sql: &str) -> RunRef {
        RunRef { sql: sql.into(), started_at_ms: 1_700_000_000_000, duration_ms: 5, user: Some("ann".into()), ..Default::default() }
    }

    /// The run's text is a literal and its ids are ids: text that would end
    /// the literal, or an id that isn't one, can't become SQL.
    #[test]
    fn the_run_never_becomes_sql() {
        let evil = "select 1 where x = '\\' ; drop table t; --'";
        for kind in [ConnectorKind::Postgres, ConnectorKind::Mysql, ConnectorKind::Mssql, ConnectorKind::Oracle, ConnectorKind::Clickhouse] {
            let mut r = run(evil);
            r.session_id = Some("12; drop table t".into());
            r.query_id = Some("x'; drop table t; --".into());
            let p = plan(kind, &r, "").unwrap_or_else(|_| panic!("{kind:?}"));
            assert!(!p.sql.contains("12; drop") && !p.sql.contains("x'; drop"), "{kind:?}: {}", p.sql);
            // The text is there only inside a literal: outside literals, no `drop`.
            let outside = crate::sql::code_text(&p.sql, kind);
            assert!(!outside.to_ascii_lowercase().contains("drop table"), "{kind:?}: {outside}");
        }
        let mut r = run("select 1");
        r.query_id = Some("01b2c3d4-0000-1111".into());
        let p = plan(ConnectorKind::Snowflake, &r, "").unwrap();
        assert!(p.sql.contains("query_id = '01b2c3d4-0000-1111'"), "{}", p.sql);
        r.query_id = Some("a' or '1'='1".into());
        assert!(matches!(plan(ConnectorKind::Snowflake, &r, ""), Err(ServerDetails::NotFound { .. })));
    }

    #[test]
    fn each_database_reads_its_own_statistics() {
        let mut r = run("select * from t");
        r.session_id = Some("4242".into());
        let pg = plan(ConnectorKind::Postgres, &r, "PostgreSQL 16.2 on aarch64").unwrap();
        assert!(pg.sql.contains("pg_stat_statements") && pg.sql.contains("(a.pid = 4242) DESC") && pg.sql.contains("mean_exec_time"), "{}", pg.sql);
        // Without the id: the session whose last query it is, never the catalog session itself.
        let no_id = plan(ConnectorKind::Postgres, &run("select * from t"), "PostgreSQL 16.2").unwrap();
        assert!(no_id.sql.contains("a.pid <> pg_backend_pid()") && !no_id.sql.contains("DESC, a.state_change"), "{}", no_id.sql);
        let pg12 = plan(ConnectorKind::Postgres, &r, "PostgreSQL 12.9").unwrap();
        assert!(pg12.sql.contains("mean_time") && !pg12.sql.contains("query_id"), "{}", pg12.sql);
        r.redshift = true;
        let rs = plan(ConnectorKind::Postgres, &r, "").unwrap();
        assert!(rs.sql.contains("sys_query_history") && rs.sql.contains("session_id = 4242"), "{}", rs.sql);
        r.redshift = false;
        let my = plan(ConnectorKind::Mysql, &r, "").unwrap();
        assert!(my.sql.contains("events_statements_history") && my.sql.contains("PROCESSLIST_ID = 4242") && my.check.is_some());
        // Not a newer, shorter statement that starts the same: the text whole unless the server cut it.
        assert!(my.sql.contains("h.SQL_TEXT = 'select * from t' OR (CHAR_LENGTH(h.SQL_TEXT) >= 1024"), "{}", my.sql);
        assert!(plan(ConnectorKind::Mssql, &r, "").unwrap().sql.contains("session_id = 4242"));
        assert!(plan(ConnectorKind::Oracle, &r, "").unwrap().sql.contains("x.sid = 4242"));
        r.query_id = Some("q-1".into());
        assert!(plan(ConnectorKind::Clickhouse, &r, "").unwrap().sql.contains("query_id = 'q-1'"));
        for k in [ConnectorKind::Duckdb, ConnectorKind::Sqlite, ConnectorKind::Neo4j] {
            assert!(matches!(plan(k, &r, ""), Err(ServerDetails::Unsupported { .. })), "{k:?}");
        }
    }

    /// MySQL and MariaDB with performance_schema off say so, with the setting.
    #[test]
    fn performance_schema_off_is_explained() {
        let p = plan(ConnectorKind::Mysql, &run("select 1"), "").unwrap();
        let (_, judge) = p.check.unwrap();
        assert!(judge(&[Some("1".into()), Some("YES".into())], &run("x")).is_none());
        let off = judge(&[Some("0".into()), None], &run("x"));
        assert!(matches!(&off, Some(ServerDetails::Missing { grant: Some(g), .. }) if g.contains("performance_schema=ON")), "{off:?}");
        // On, but not keeping each session's statements.
        let no_history = judge(&[Some("1".into()), Some("NO".into())], &run("x"));
        assert!(matches!(&no_history, Some(ServerDetails::Missing { grant: Some(g), .. }) if g.contains("events_statements_history")), "{no_history:?}");
    }

    /// Each missing privilege, from the server's own error, with the grant
    /// for a DBA; an error the map doesn't know is left as it is.
    #[test]
    fn missing_privileges_say_what_to_grant() {
        let r = run("select 1");
        let e = |code: &str, msg: &str| ConnectorError::query(msg).with_code(code);
        let grant = |kind, err: ConnectorError, version: &str| match refusal(kind, &err, &r, version) {
            Some(ServerDetails::Missing { grant, message }) => (message, grant.unwrap_or_default()),
            other => panic!("{kind:?}: {other:?}"),
        };
        assert!(
            grant(ConnectorKind::Postgres, e("42P01", "relation \"pg_stat_statements\" does not exist"), "").1.contains("CREATE EXTENSION pg_stat_statements")
        );
        assert!(
            grant(ConnectorKind::Postgres, e("55000", "pg_stat_statements must be loaded via \"shared_preload_libraries\""), "")
                .1
                .contains("shared_preload_libraries")
        );
        assert_eq!(grant(ConnectorKind::Postgres, e("42501", "permission denied for view pg_stat_statements"), "").1, "GRANT pg_read_all_stats TO ann;");
        assert_eq!(
            grant(ConnectorKind::Mysql, e("1142 (42000)", "SELECT command denied to user 'ann'@'%' for table 'events_statements_history'"), "").1,
            "GRANT SELECT ON performance_schema.* TO 'ann'@'%';"
        );
        let sql_server = e("297 (line 1)", "The user does not have permission to perform this action.");
        assert_eq!(grant(ConnectorKind::Mssql, sql_server.clone(), "Microsoft SQL Server 2019 (RTM)").1, "GRANT VIEW SERVER STATE TO [ann];");
        assert_eq!(grant(ConnectorKind::Mssql, sql_server, "Microsoft SQL Server 2022 (RTM-CU12)").1, "GRANT VIEW SERVER PERFORMANCE STATE TO [ann];");
        assert!(grant(ConnectorKind::Oracle, e("ORA-00942", "ORA-00942: table or view does not exist"), "").1.contains("GRANT SELECT ON V_$SQL TO ann;"));
        assert_eq!(
            grant(
                ConnectorKind::Clickhouse,
                e("497 (ACCESS_DENIED)", "ann: Not enough privileges. To execute this query, it's necessary to have the grant SELECT"),
                ""
            )
            .1,
            "GRANT SELECT ON system.query_log TO ann;"
        );
        let mut rs = r.clone();
        rs.redshift = true;
        assert!(
            matches!(refusal(ConnectorKind::Postgres, &e("42501", "permission denied for relation sys_query_history"), &rs, ""), Some(ServerDetails::Missing { grant: Some(g), .. }) if g.contains("sys:monitor"))
        );
        // A user name that isn't a plain one is quoted as the database quotes it.
        let odd = RunRef { user: Some("Ann]x'".into()), ..r.clone() };
        let g = |kind, err: ConnectorError, version: &str| match refusal(kind, &err, &odd, version) {
            Some(ServerDetails::Missing { grant, .. }) => grant.unwrap_or_default(),
            other => panic!("{other:?}"),
        };
        assert_eq!(g(ConnectorKind::Mssql, e("297 (line 1)", "x"), "").as_str(), "GRANT VIEW SERVER STATE TO [Ann]]x'];");
        assert_eq!(g(ConnectorKind::Mysql, e("1142 (42000)", "x"), "").as_str(), "GRANT SELECT ON performance_schema.* TO 'Ann]x'''@'%';");
        assert_eq!(g(ConnectorKind::Postgres, e("42501", "permission denied"), "").as_str(), "GRANT pg_read_all_stats TO \"Ann]x'\";");
        let upper = RunRef { user: Some("Ann".into()), ..r.clone() };
        assert!(
            matches!(refusal(ConnectorKind::Postgres, &e("42501", "permission denied"), &upper, ""), Some(ServerDetails::Missing { grant: Some(g), .. }) if g == "GRANT pg_read_all_stats TO \"Ann\";")
        );
        // Not a privilege: as the server wrote it.
        assert_eq!(refusal(ConnectorKind::Postgres, &e("57P01", "terminating connection due to administrator command"), &r, ""), None);
        assert_eq!(refusal(ConnectorKind::Oracle, &e("ORA-03113", "ORA-03113: end-of-file on communication channel"), &r, ""), None);
    }

    #[test]
    fn a_row_is_its_columns_in_words() {
        let d = found("V$SQL", None, vec!["Executions".into(), "Disk reads".into(), "SQL id".into()], vec![Some("3".into()), None, Some("".into())]);
        assert_eq!(d, ServerDetails::Found { source: "V$SQL".into(), items: vec![DetailItem { label: "Executions".into(), value: "3".into() }], note: None });
    }
}
