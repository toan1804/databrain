//! SQLite connector (bundled libsqlite3, runs on blocking threads).

use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use databrain_auth::{AuthMethodKind, CredentialSource};
use databrain_connector_core::value::Column;
use databrain_connector_core::{
    BatchBuilder, Capabilities, ColType, ColumnInfo, ConnectionConfig, Connector, ConnectorError, ConnectorInfo, ConnectorKind, DbObject, ErrorKind,
    ExecOptions, ExecSummary, FieldSpec, ForeignKey, ObjectDetail, ObjectKind, QueryStream, Result, SchemaInfo, Session, StreamEvent, StreamSender, Value,
    quote_ident,
};
use rusqlite::types::ValueRef;
use rusqlite::{OpenFlags, ffi};

#[derive(Debug, Default)]
pub struct SqliteConnector;

impl SqliteConnector {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Connector for SqliteConnector {
    fn validate(&self, cfg: &ConnectionConfig) -> std::result::Result<(), String> {
        if cfg.file_path.as_deref().is_none_or(|p| p.trim().is_empty()) {
            return Err("Choose a database file".into());
        }
        Ok(())
    }

    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            kind: ConnectorKind::Sqlite,
            traits: ConnectorKind::Sqlite.traits(),
            display_name: "SQLite",
            default_port: None,
            uses_file: true,
            auth_methods: vec![AuthMethodKind::None],
            capabilities: Capabilities { ssh: false },
            fields: vec![FieldSpec::new("file_path", "Database file").required().placeholder("/path/to/database.db")],
            note: None,
        }
    }

    async fn connect(&self, cfg: &ConnectionConfig, _creds: Arc<dyn CredentialSource>) -> Result<Box<dyn Session>> {
        let path =
            cfg.file_path.clone().filter(|p| !p.trim().is_empty()).ok_or_else(|| ConnectorError::config("SQLite connection needs a database file path"))?;
        let read_only = cfg.read_only;
        let conn = tokio::task::spawn_blocking(move || open(&path, read_only)).await.map_err(|e| ConnectorError::internal(e.to_string()))??;
        Ok(Box::new(SqliteSession { interrupt: Arc::new(conn.get_interrupt_handle()), conn: Arc::new(Mutex::new(conn)), running: Default::default() }))
    }
}

fn open(path: &str, read_only: bool) -> Result<rusqlite::Connection> {
    let is_memory = path == ":memory:";
    if !is_memory && read_only && !Path::new(path).exists() {
        return Err(ConnectorError::connection(format!("database file not found: {path}")));
    }
    let mut flags = OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    flags |= if read_only { OpenFlags::SQLITE_OPEN_READ_ONLY } else { OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE };
    // Not opening the file is not reaching the database (a connection
    // error, as for a server), not a query that failed.
    let conn =
        rusqlite::Connection::open_with_flags(path, flags).map_err(|e| ConnectorError::connection(format!("cannot open {path}: {}", map_err(e).message)))?;
    conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(map_err)?;
    Ok(conn)
}

fn map_err(e: rusqlite::Error) -> ConnectorError {
    match &e {
        rusqlite::Error::SqliteFailure(fe, msg) => {
            if fe.code == ffi::ErrorCode::OperationInterrupted {
                return ConnectorError::cancelled();
            }
            let text = msg.clone().unwrap_or_else(|| fe.to_string());
            ConnectorError::query(text).with_code(fe.extended_code.to_string())
        }
        rusqlite::Error::SqlInputError { error, msg, offset, .. } => {
            ConnectorError::query(msg.clone()).with_code(error.extended_code.to_string()).with_position(u32::try_from(*offset + 1).ok())
        }
        _ => ConnectorError::query(e.to_string()),
    }
}

pub struct SqliteSession {
    conn: Arc<Mutex<rusqlite::Connection>>,
    interrupt: Arc<rusqlite::InterruptHandle>,
    running: Arc<Running>,
}

/// Which statement holds the connection, so Stop interrupts only its own
/// statement: SQLite's interrupt stops whatever runs on the connection, so
/// a Stop for a statement still waiting for it stopped the one running, and
/// a Stop that arrived as a statement ended (the run loop cutting a result
/// at its memory cap) could stop the next one.
#[derive(Default)]
struct Running {
    current: Mutex<u64>,
    next: std::sync::atomic::AtomicU64,
}

impl Running {
    /// A new statement's number (never 0).
    fn ticket(&self) -> u64 {
        self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Statement `id` holds the connection (called with the connection's
    /// lock held) until the returned guard drops.
    fn start(self: &Arc<Self>, id: u64) -> RunningGuard {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = id;
        RunningGuard(self.clone(), id)
    }

    /// Run `f` (the interrupt) only while statement `id` holds the connection.
    fn interrupt_if(&self, id: u64, f: impl FnOnce()) {
        let current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if *current == id {
            f();
        }
    }
}

struct RunningGuard(Arc<Running>, u64);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        let mut current = self.0.current.lock().unwrap_or_else(|e| e.into_inner());
        if *current == self.1 {
            *current = 0;
        }
    }
}

impl SqliteSession {
    async fn with_conn<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&rusqlite::Connection) -> Result<T> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let guard = conn.lock().map_err(|_| ConnectorError::internal("connection lock poisoned"))?;
            f(&guard)
        })
        .await
        .map_err(|e| ConnectorError::internal(e.to_string()))?
    }
}

/// Map an SQLite declared type to a column type using SQLite affinity rules.
fn affinity(decl: &str) -> Option<ColType> {
    let d = decl.to_ascii_uppercase();
    if d.is_empty() {
        None
    } else if d.contains("INT") {
        Some(ColType::Int64)
    } else if d.contains("CHAR") || d.contains("CLOB") || d.contains("TEXT") {
        Some(ColType::Utf8)
    } else if d.contains("BLOB") {
        Some(ColType::Binary)
    } else if d.contains("REAL") || d.contains("FLOA") || d.contains("DOUB") {
        Some(ColType::Float64)
    } else if d.starts_with("BOOL") {
        Some(ColType::Bool)
    } else {
        // NUMERIC affinity (DECIMAL, DATE, DATETIME...): values vary; infer.
        None
    }
}

/// Infer a column type from sample values when there is no usable affinity.
fn infer(values: impl Iterator<Item = ValueKind>) -> ColType {
    let (mut int, mut real, mut text, mut blob) = (false, false, false, false);
    for v in values {
        match v {
            ValueKind::Null => {}
            ValueKind::Int => int = true,
            ValueKind::Real => real = true,
            ValueKind::Text => text = true,
            ValueKind::Blob => blob = true,
        }
    }
    match (int, real, text, blob) {
        (_, _, false, true) if !int && !real => ColType::Binary,
        (true, false, false, false) => ColType::Int64,
        (_, true, false, false) => ColType::Float64,
        _ => ColType::Utf8,
    }
}

#[derive(Clone, Copy)]
enum ValueKind {
    Null,
    Int,
    Real,
    Text,
    Blob,
}

fn to_value(v: ValueRef<'_>) -> (Value, ValueKind) {
    match v {
        ValueRef::Null => (Value::Null, ValueKind::Null),
        ValueRef::Integer(i) => (Value::Int(i), ValueKind::Int),
        ValueRef::Real(f) => (Value::Float(f), ValueKind::Real),
        ValueRef::Text(t) => (Value::Text(String::from_utf8_lossy(t).into_owned()), ValueKind::Text),
        ValueRef::Blob(b) => (Value::Bytes(b.to_vec()), ValueKind::Blob),
    }
}

/// Whether column type `t` holds `v` as it is (not NULL, not rounded).
fn fits(t: ColType, v: &Value) -> bool {
    match (t, v) {
        (_, Value::Null) => true,
        (ColType::Int64, Value::Int(_)) => true,
        // Whole numbers SQLite keeps as REAL fit within 2^53.
        (ColType::Int64, Value::Float(f)) => f.fract() == 0.0 && f.abs() < 9.0e15,
        (ColType::Float64, Value::Float(_)) => true,
        (ColType::Float64, Value::Int(i)) => i.unsigned_abs() <= 1 << 53,
        (ColType::Bool, Value::Int(i)) => *i == 0 || *i == 1,
        (ColType::Binary, Value::Bytes(_) | Value::Text(_)) => true,
        (ColType::Utf8, _) => true,
        _ => false,
    }
}

/// Names and declared types of a statement's columns.
fn column_meta(stmt: &rusqlite::Statement<'_>) -> Vec<(String, String)> {
    stmt.columns().map(|c| (c.name().to_string(), c.decl_type().unwrap_or("").to_string())).collect()
}

/// Runs on a blocking thread; streams rows through `tx`. Returns the
/// summary to send as `Done` once the connection is let go (`None`: the
/// reader went away).
fn run_query(conn: &rusqlite::Connection, sql: &str, opts: &ExecOptions, tx: &StreamSender) -> Result<Option<ExecSummary>> {
    let mut stmt = conn.prepare(sql).map_err(map_err)?;
    let ncols = stmt.column_count();
    if ncols == 0 {
        let n = stmt.raw_execute().map_err(map_err)?;
        return Ok(Some(ExecSummary { rows_affected: Some(n as u64) }));
    }

    let batch_size = opts.batch_size.max(1);
    let mut rows = stmt.raw_query();

    // Buffer the first batch to infer types for columns without affinity.
    // The columns are read at the first step, not before: SQLite prepares
    // against the schema it last read, and sees a table another connection
    // changed (other columns, in another order) only when the statement
    // runs, preparing it again.
    let mut first: Vec<Vec<Value>> = Vec::with_capacity(batch_size);
    let mut meta: Option<Vec<(String, String)>> = None;
    let mut kinds: Vec<Vec<ValueKind>> = Vec::new();
    let mut exhausted = false;
    // The row limit: SQLite makes rows as they're read, so it stops there.
    let max = opts.max_rows.unwrap_or(usize::MAX);
    let mut taken = 0usize;
    while first.len() < batch_size {
        if first.len() >= max {
            exhausted = true;
            break;
        }
        if opts.cancel.is_cancelled() {
            return Err(ConnectorError::cancelled());
        }
        match rows.next().map_err(map_err)? {
            Some(row) => {
                let n = meta.get_or_insert_with(|| column_meta(row.as_ref())).len();
                kinds.resize_with(n, Vec::new);
                let mut r = Vec::with_capacity(n);
                for (i, k) in kinds.iter_mut().enumerate() {
                    let (v, kind) = to_value(row.get_ref(i).map_err(map_err)?);
                    k.push(kind);
                    r.push(v);
                }
                first.push(r);
            }
            None => {
                exhausted = true;
                break;
            }
        }
    }
    // No row: the statement ran (and was prepared again if it had to be),
    // or no row was asked for.
    let (meta, mut rows) = match meta {
        Some(m) => (m, Some(rows)),
        None => {
            drop(rows);
            (column_meta(&stmt), None)
        }
    };
    kinds.resize_with(meta.len(), Vec::new);
    let ncols = meta.len();

    let columns: Vec<Column> = meta
        .iter()
        .zip(kinds.iter())
        .enumerate()
        .map(|(i, ((name, decl), k))| {
            // SQLite keeps any value in any column: the declared type only
            // when every value read fits it (`'n/a'` in an INTEGER column
            // would show as NULL), else the type the values need.
            let t = affinity(decl).filter(|t| first.iter().all(|r| fits(*t, &r[i]))).unwrap_or_else(|| infer(k.iter().copied()));
            let db_type = if decl.is_empty() { "ANY" } else { decl };
            Column::new(name.clone(), t, db_type)
        })
        .collect();

    let mut builder = BatchBuilder::new(&columns, batch_size);
    if !tx.blocking_send(Ok(StreamEvent::Schema(builder.schema()))) {
        return Ok(None);
    }
    for r in first {
        builder.push_row(r);
        taken += 1;
    }

    if !exhausted {
        loop {
            if taken >= max {
                break;
            }
            if builder.is_full() && !tx.blocking_send(Ok(StreamEvent::Batch(builder.finish()?))) {
                return Ok(None);
            }
            if opts.cancel.is_cancelled() {
                return Err(ConnectorError::cancelled());
            }
            let Some(rows) = rows.as_mut() else { break };
            match rows.next().map_err(map_err)? {
                Some(row) => {
                    let mut r = Vec::with_capacity(ncols);
                    for i in 0..ncols {
                        r.push(to_value(row.get_ref(i).map_err(map_err)?).0);
                    }
                    builder.push_row(r);
                    taken += 1;
                }
                None => break,
            }
        }
    }
    if !builder.is_empty() && !tx.blocking_send(Ok(StreamEvent::Batch(builder.finish()?))) {
        return Ok(None);
    }
    for n in builder.notices(None) {
        tx.blocking_send(Ok(StreamEvent::Notice(n)));
    }
    Ok(Some(ExecSummary::default()))
}

#[async_trait]
impl Session for SqliteSession {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Sqlite
    }

    async fn server_version(&self) -> Result<String> {
        Ok(format!("SQLite {}", rusqlite::version()))
    }

    fn transaction_state(&self) -> databrain_connector_core::TxState {
        use databrain_connector_core::TxState;
        // SQLite knows: autocommit is off between BEGIN and COMMIT. Busy
        // (a statement running): can't ask.
        match self.conn.try_lock() {
            Ok(c) if c.is_autocommit() => TxState::None,
            Ok(_) => TxState::Open,
            Err(_) => TxState::Unknown,
        }
    }

    async fn ping(&self) -> Result<()> {
        self.with_conn(|c| c.query_row("select 1", [], |_| Ok(())).map_err(map_err)).await
    }

    async fn execute(&self, stmt: databrain_connector_core::Statement<'_>, opts: ExecOptions) -> Result<QueryStream> {
        let sql = stmt.sql();
        let (tx, stream) = QueryStream::channel(4);
        let conn = self.conn.clone();
        let sql = sql.to_string();

        // Interrupt this statement when cancellation is requested: only
        // while it holds the connection (see [`Running`]).
        let interrupt_token = opts.cancel.clone();
        let done = tokio_util::sync::CancellationToken::new();
        let done_guard = done.clone();
        let interrupt = self.interrupt.clone();
        let (running, id) = (self.running.clone(), self.running.ticket());
        let watch = running.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = done.cancelled() => {}
                _ = interrupt_token.cancelled() => watch.interrupt_if(id, || interrupt.interrupt()),
            }
        });

        tokio::task::spawn_blocking(move || {
            let _done = done_guard.drop_guard();
            let guard = match conn.lock() {
                Ok(g) => g,
                Err(_) => {
                    tx.blocking_send(Err(ConnectorError::internal("connection lock poisoned")));
                    return;
                }
            };
            // Ends (before the connection is let go) when the statement does.
            let running = running.start(id);
            // Stopped while it waited for the connection: it doesn't run.
            let end = if opts.cancel.is_cancelled() {
                Err(ConnectorError::cancelled())
            } else {
                run_query(&guard, &sql, &opts, &tx)
                    .map_err(|e| if opts.cancel.is_cancelled() && e.kind != ErrorKind::Cancelled { ConnectorError::cancelled() } else { e })
            };
            // The end is sent once the connection is let go: a reader that
            // asks for the transaction state when the statement ends got
            // `Unknown` (the lock still held) and saw no transaction.
            drop(running);
            drop(guard);
            match end {
                Ok(Some(summary)) => tx.blocking_send(Ok(StreamEvent::Done(summary))),
                Ok(None) => true,
                Err(e) => tx.blocking_send(Err(e)),
            };
        });
        Ok(stream)
    }

    async fn list_schemas(&self) -> Result<Vec<SchemaInfo>> {
        self.with_conn(|c| {
            let mut stmt = c.prepare("PRAGMA database_list").map_err(map_err)?;
            let names = stmt.query_map([], |r| r.get::<_, String>(1)).map_err(map_err)?.collect::<std::result::Result<Vec<_>, _>>().map_err(map_err)?;
            Ok(names.into_iter().filter(|n| n != "temp").map(|name| SchemaInfo { is_default: name == "main", name, catalog: None }).collect())
        })
        .await
    }

    /// `PRAGMA schema_version` of each attached database: SQLite bumps it
    /// on every schema change.
    /// `PRAGMA schema_version` per attached database: it changes with any DDL.
    async fn explorer_fingerprints(&self) -> Result<Option<std::collections::HashMap<String, String>>> {
        let schemas = self.list_schemas().await?;
        self.with_conn(move |c| {
            let mut out = std::collections::HashMap::new();
            for s in schemas {
                let v: i64 =
                    c.query_row(&format!("PRAGMA {}.schema_version", quote_ident(ConnectorKind::Sqlite, &s.name)), [], |r| r.get(0)).map_err(map_err)?;
                out.insert(s.name, v.to_string());
            }
            Ok(Some(out))
        })
        .await
    }

    async fn list_objects(&self, schema: &str) -> Result<Vec<DbObject>> {
        let schema = schema.to_string();
        self.with_conn(move |c| {
            let sql = format!(
                "SELECT name, type FROM {}.sqlite_master \
                 WHERE type IN ('table','view') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY type, name",
                quote_ident(ConnectorKind::Sqlite, &schema)
            );
            let mut stmt = c.prepare(&sql).map_err(map_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(map_err)?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(map_err)?;
            Ok(rows
                .into_iter()
                .map(|(name, t)| DbObject {
                    schema: schema.clone(),
                    name,
                    kind: if t == "view" { ObjectKind::View } else { ObjectKind::Table },
                    comment: None,
                    row_estimate: None,
                })
                .collect())
        })
        .await
    }

    async fn table_layout(&self, schema: &str, name: &str) -> Result<databrain_connector_core::TableLayout> {
        use databrain_connector_core::{TableLayout, group_indexes, query_text, quote_literal, truthy};
        let (s, t) = (quote_literal(schema), quote_literal(name));
        let idx = query_text(
            self,
            &format!(
                "SELECT il.name, coalesce(ii.name, '(expression)'), il.\"unique\", il.origin = 'pk', NULL \
                 FROM pragma_index_list({t}, {s}) il JOIN pragma_index_info(il.name, {s}) ii \
                 ORDER BY il.origin = 'pk' DESC, il.name, ii.seqno"
            ),
        )
        .await?;
        let mut indexes =
            group_indexes(idx.into_iter().map(|r| (r[0].clone().unwrap_or_default(), r[1].clone().unwrap_or_default(), truthy(&r[2]), truthy(&r[3]), None)));
        // INTEGER PRIMARY KEY is the rowid: no entry in index_list.
        if !indexes.iter().any(|i| i.primary) {
            let pk = TableLayout::from_columns(&self.describe(schema, name).await?.columns).indexes;
            indexes.splice(0..0, pk);
        }
        let mut l = TableLayout { indexes, ..Default::default() };
        // Rows: ANALYZE's statistics when there are some (the first number of
        // any of the table's rows there), else a count (a local file).
        let stat = query_text(
            self,
            &format!(
                "SELECT stat FROM {}.sqlite_stat1 WHERE tbl = {t} ORDER BY idx IS NULL DESC LIMIT 1",
                databrain_connector_core::quote_ident(ConnectorKind::Sqlite, schema)
            ),
        )
        .await
        .ok()
        .and_then(|r| r.first().and_then(|r| r[0].clone()))
        .and_then(|s| s.split_whitespace().next().and_then(|n| n.parse().ok()));
        l.row_estimate = match stat {
            Some(n) => Some(n),
            None => query_text(
                self,
                &format!(
                    "SELECT count(*) FROM {}.{}",
                    databrain_connector_core::quote_ident(ConnectorKind::Sqlite, schema),
                    databrain_connector_core::quote_ident(ConnectorKind::Sqlite, name)
                ),
            )
            .await
            .ok()
            .and_then(|r| r.first().and_then(|r| r[0].as_deref()).and_then(|x| x.parse().ok())),
        };
        Ok(l)
    }

    async fn describe(&self, schema: &str, name: &str) -> Result<ObjectDetail> {
        let (schema, name) = (schema.to_string(), name.to_string());
        self.with_conn(move |c| {
            let q_schema = quote_ident(ConnectorKind::Sqlite, &schema);
            let (kind, ddl): (String, Option<String>) = c
                .query_row(&format!("SELECT type, sql FROM {q_schema}.sqlite_master WHERE name = ?1"), [&name], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => ConnectorError::query(format!("object not found: {schema}.{name}")),
                    e => map_err(e),
                })?;
            let mut stmt = c.prepare(&format!("PRAGMA {q_schema}.table_info({})", quote_ident(ConnectorKind::Sqlite, &name))).map_err(map_err)?;
            let columns = stmt
                .query_map([], |r| {
                    Ok(ColumnInfo {
                        name: r.get(1)?,
                        data_type: r.get::<_, String>(2)?,
                        nullable: r.get::<_, i64>(3)? == 0,
                        default: r.get(4)?,
                        is_primary_key: r.get::<_, i64>(5)? > 0,
                        comment: None,
                    })
                })
                .map_err(map_err)?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(map_err)?;
            let foreign_keys = sqlite_fks(c, &q_schema, &schema, &name)?;
            Ok(ObjectDetail {
                object: DbObject { schema, name, kind: if kind == "view" { ObjectKind::View } else { ObjectKind::Table }, comment: None, row_estimate: None },
                columns,
                ddl,
                foreign_keys,
            })
        })
        .await
    }
}

fn sqlite_fks(c: &rusqlite::Connection, q_schema: &str, schema: &str, table: &str) -> Result<Vec<ForeignKey>> {
    let mut stmt = c.prepare(&format!("PRAGMA {q_schema}.foreign_key_list({})", quote_ident(ConnectorKind::Sqlite, table))).map_err(map_err)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?)))
        .map_err(map_err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(map_err)?;
    let mut out: Vec<(i64, ForeignKey)> = Vec::new();
    for (id, ref_table, from, to) in rows {
        let to = to.unwrap_or_default();
        match out.iter_mut().find(|(i, _)| *i == id) {
            Some((_, fk)) => {
                fk.columns.push(from);
                fk.ref_columns.push(to);
            }
            None => out.push((id, ForeignKey { columns: vec![from], ref_schema: schema.to_string(), ref_table, ref_columns: vec![to] })),
        }
    }
    // `REFERENCES parent` without a column list points at the parent's
    // primary key: SQLite reports no column, so name the key's columns.
    for (_, fk) in &mut out {
        if fk.ref_columns.iter().any(|c| c.is_empty()) {
            let pk = primary_key_columns(c, q_schema, &fk.ref_table)?;
            if pk.len() == fk.ref_columns.len() {
                fk.ref_columns = pk;
            }
        }
    }
    Ok(out.into_iter().map(|(_, f)| f).collect())
}

/// A table's primary key columns, in key order (empty: none, or no such table).
fn primary_key_columns(c: &rusqlite::Connection, q_schema: &str, table: &str) -> Result<Vec<String>> {
    let mut stmt = c.prepare(&format!("PRAGMA {q_schema}.table_info({})", quote_ident(ConnectorKind::Sqlite, table))).map_err(map_err)?;
    let mut cols = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(5)?, r.get::<_, String>(1)?)))
        .map_err(map_err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(map_err)?;
    cols.retain(|(pk, _)| *pk > 0);
    cols.sort_by_key(|(pk, _)| *pk);
    Ok(cols.into_iter().map(|(_, n)| n).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use databrain_auth::{AuthMethod, InlineCredentialSource};
    use databrain_connector_core::CancellationToken;
    use databrain_connector_core::arrow::array::AsArray;
    use databrain_connector_core::arrow::datatypes::{DataType, Int64Type};

    fn cfg(path: &str) -> ConnectionConfig {
        let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
        c.file_path = Some(path.into());
        c
    }

    async fn session() -> Box<dyn Session> {
        let creds = Arc::new(InlineCredentialSource::new(AuthMethod::None, None));
        SqliteConnector.connect(&cfg(":memory:"), creds).await.unwrap()
    }

    async fn exec(s: &dyn Session, sql: &str) -> databrain_connector_core::Collected {
        s.execute(databrain_connector_core::Statement::internal(sql), ExecOptions::default()).await.unwrap().collect().await.unwrap()
    }

    /// A table another connection changed (dropped and made again with its
    /// columns in another order, or with one more): the columns come with
    /// the table's new names, order and count, with rows or without. SQLite
    /// prepares against the schema it last read and sees the change only
    /// at the first step: columns read before it were the old ones (a
    /// combined query then pushed a filter onto the wrong column).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn columns_follow_a_table_another_connection_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db").to_string_lossy().into_owned();
        let creds = || Arc::new(InlineCredentialSource::new(AuthMethod::None, None));
        let a = SqliteConnector.connect(&cfg(&path), creds()).await.unwrap();
        let b = SqliteConnector.connect(&cfg(&path), creds()).await.unwrap();
        exec(b.as_ref(), "create table pair (a integer, b text)").await;
        exec(b.as_ref(), "insert into pair values (1, 'x')").await;
        let names = |c: &databrain_connector_core::Collected| c.schema.as_ref().unwrap().fields().iter().map(|f| f.name().clone()).collect::<Vec<_>>();
        assert_eq!(names(&exec(a.as_ref(), "select * from pair").await), ["a", "b"]);
        exec(b.as_ref(), "drop table pair").await;
        exec(b.as_ref(), "create table pair (b text, a integer, c integer)").await;
        // No rows: the new columns all the same.
        assert_eq!(names(&exec(a.as_ref(), "select * from pair").await), ["b", "a", "c"]);
        assert_eq!(names(&exec(a.as_ref(), "select * from pair where 0").await), ["b", "a", "c"]);
        exec(b.as_ref(), "insert into pair values ('y', 2, 3)").await;
        let got = exec(a.as_ref(), "select * from pair").await;
        assert_eq!(names(&got), ["b", "a", "c"]);
        let batch = &got.batches[0];
        assert_eq!(batch.column(0).as_string::<i32>().value(0), "y");
        assert_eq!(batch.column(1).as_primitive::<Int64Type>().value(0), 2);
        assert_eq!(batch.column(2).as_primitive::<Int64Type>().value(0), 3);
        // Fewer columns again.
        exec(b.as_ref(), "drop table pair").await;
        exec(b.as_ref(), "create table pair (z integer)").await;
        exec(b.as_ref(), "insert into pair values (7)").await;
        let got = exec(a.as_ref(), "select * from pair").await;
        assert_eq!(names(&got), ["z"]);
        assert_eq!(got.batches[0].column(0).as_primitive::<Int64Type>().value(0), 7);
    }

    /// A statement that has ended has let the connection go: the
    /// transaction state read right after it is known (it was `Unknown`
    /// now and then, and the engine saw no transaction after BEGIN).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn transaction_state_is_known_once_a_statement_ends() {
        use databrain_connector_core::TxState;
        let s = session().await;
        exec(s.as_ref(), "create table t(a int)").await;
        for _ in 0..300 {
            exec(s.as_ref(), "begin").await;
            assert_eq!(s.transaction_state(), TxState::Open);
            exec(s.as_ref(), "insert into t values (1)").await;
            assert_eq!(s.transaction_state(), TxState::Open);
            exec(s.as_ref(), "select a from t").await;
            assert_eq!(s.transaction_state(), TxState::Open);
            exec(s.as_ref(), "rollback").await;
            assert_eq!(s.transaction_state(), TxState::None);
        }
    }

    #[tokio::test]
    async fn schema_fingerprint_changes_with_ddl_only() {
        let s = session().await;
        exec(s.as_ref(), "create table t(id integer primary key)").await;
        let f = |m: Option<std::collections::HashMap<String, String>>| m.unwrap()["main"].clone();
        let a = f(s.explorer_fingerprints().await.unwrap());
        exec(s.as_ref(), "insert into t values (1)").await;
        assert_eq!(a, f(s.explorer_fingerprints().await.unwrap()), "data change");
        exec(s.as_ref(), "alter table t add column name text").await;
        assert_ne!(a, f(s.explorer_fingerprints().await.unwrap()), "schema change");
    }

    #[tokio::test]
    async fn query_types_and_batches() {
        let s = session().await;
        exec(s.as_ref(), "create table t(id integer primary key, name text, score real, data blob, d)").await;
        let r = exec(s.as_ref(), "insert into t(name, score, data, d) values ('a', 1.5, x'00ff', 1), ('b', null, null, 2.5)").await;
        assert_eq!(r.summary.rows_affected, Some(2));

        let r = exec(s.as_ref(), "select * from t order by id").await;
        let schema = r.schema.clone().unwrap();
        assert_eq!(schema.field(0).data_type(), &DataType::Int64);
        assert_eq!(schema.field(1).data_type(), &DataType::Utf8);
        assert_eq!(schema.field(2).data_type(), &DataType::Float64);
        assert_eq!(schema.field(3).data_type(), &DataType::Binary);
        assert_eq!(schema.field(4).data_type(), &DataType::Float64); // inferred
        assert_eq!(r.num_rows(), 2);
    }

    /// A value that doesn't fit its column's declared type (SQLite keeps
    /// it): the column takes the type the values need, nothing shows as
    /// NULL. Columns whose values fit keep their declared type.
    #[tokio::test]
    async fn values_that_dont_fit_the_declared_type_are_kept() {
        let s = session().await;
        exec(s.as_ref(), "create table t(n integer, r real, flag boolean, ok integer)").await;
        exec(s.as_ref(), "insert into t values (1, 1.5, 1, 7), ('n/a', 'unknown', 2, 8), (2.5, x'00', 0, 9)").await;
        let r = exec(s.as_ref(), "select * from t").await;
        let schema = r.schema.clone().unwrap();
        assert_eq!(schema.field(0).data_type(), &DataType::Utf8);
        assert_eq!(schema.field(1).data_type(), &DataType::Utf8);
        assert_eq!(schema.field(2).data_type(), &DataType::Int64, "2 is not a boolean");
        assert_eq!(schema.field(3).data_type(), &DataType::Int64, "fits: declared type kept");
        let b = &r.batches[0];
        assert_eq!(b.column(0).null_count(), 0);
        assert_eq!(b.column(0).as_string::<i32>().value(1), "n/a");
        assert_eq!(b.column(1).as_string::<i32>().value(1), "unknown");
        assert!(r.notices.is_empty(), "{:?}", r.notices);
    }

    /// The row limit stops reading: only `max_rows` rows come back.
    #[tokio::test]
    async fn max_rows_is_read() {
        let s = session().await;
        let sql = "with recursive c(x) as (select 1 union all select x+1 from c where x < 5000) select x from c";
        for (batch, max) in [(100, 250), (1000, 250), (100, 5000), (100, 1)] {
            let opts = ExecOptions { batch_size: batch, max_rows: Some(max), cancel: CancellationToken::new(), ..Default::default() };
            let r = s.execute(databrain_connector_core::Statement::internal(sql), opts).await.unwrap().collect().await.unwrap();
            assert_eq!(r.num_rows(), max, "batch {batch}");
        }
    }

    /// SQLite's own tables (`sqlite_…`) are left out; a table whose name
    /// only starts like one (`sqlitex`, `sqlite1`) is listed.
    #[tokio::test]
    async fn tables_named_like_sqlite_are_listed() {
        let s = session().await;
        for sql in
            ["create table sqlitex(a)", "create table sqlite1(a)", "create table s(a integer primary key autoincrement)", "insert into s(a) values (null)"]
        {
            exec(s.as_ref(), sql).await;
        }
        let names: Vec<String> = s.list_objects("main").await.unwrap().into_iter().map(|o| o.name).collect();
        assert!(names.contains(&"sqlitex".to_string()) && names.contains(&"sqlite1".to_string()), "{names:?}");
        assert!(!names.iter().any(|n| n == "sqlite_sequence"), "{names:?}");
    }

    #[tokio::test]
    async fn batching_respects_batch_size() {
        let s = session().await;
        let opts = ExecOptions { batch_size: 100, cancel: CancellationToken::new(), ..Default::default() };
        let r = s
            .execute(
                databrain_connector_core::Statement::internal("with recursive c(x) as (select 1 union all select x+1 from c where x < 1050) select x from c"),
                opts,
            )
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(r.batches.len(), 11);
        assert_eq!(r.num_rows(), 1050);
        let last = r.batches.last().unwrap().column(0).as_primitive::<Int64Type>();
        assert_eq!(last.value(last.len() - 1), 1050);
    }

    #[tokio::test]
    async fn cancel_interrupts_long_query() {
        let s = session().await;
        let cancel = CancellationToken::new();
        let opts = ExecOptions { batch_size: 1000, cancel: cancel.clone(), ..Default::default() };
        let stream = s
            .execute(
                databrain_connector_core::Statement::internal("with recursive c(x) as (select 1 union all select x+1 from c) select count(*) from c"),
                opts,
            )
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        cancel.cancel();
        let err = tokio::time::timeout(std::time::Duration::from_secs(5), stream.collect()).await.expect("cancel should finish quickly").unwrap_err();
        assert!(err.is_cancelled(), "{err:?}");
        // Session is still usable afterwards.
        assert_eq!(exec(s.as_ref(), "select 1").await.num_rows(), 1);
    }

    /// Stop of a statement still waiting for the connection stops only it:
    /// the one running goes on, and the stopped one never runs.
    #[tokio::test(flavor = "multi_thread")]
    async fn stop_while_waiting_stops_only_that_statement() {
        let t = std::time::Duration::from_secs(10);
        let s = session().await;
        let long = "with recursive c(x) as (select 1 union all select x+1 from c where x < 3000000) select count(*) from c";
        let running = s.execute(databrain_connector_core::Statement::internal(long), ExecOptions::default()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let stop = CancellationToken::new();
        let waiting = s
            .execute(databrain_connector_core::Statement::internal("create table stopped(a)"), ExecOptions { cancel: stop.clone(), ..Default::default() })
            .await
            .unwrap();
        stop.cancel();
        let r = tokio::time::timeout(t, running.collect()).await.expect("no hang").expect("the running statement isn't stopped");
        assert_eq!(r.num_rows(), 1);
        let e = tokio::time::timeout(t, waiting.collect()).await.expect("no hang").unwrap_err();
        assert!(e.is_cancelled(), "{e:?}");
        let n = tokio::time::timeout(t, exec(s.as_ref(), "select count(*) from sqlite_master where name = 'stopped'")).await.expect("no hang");
        assert_eq!(n.batches[0].column(0).as_primitive::<Int64Type>().value(0), 0, "it never ran");
    }

    /// The interrupt reaches a statement only while it holds the connection:
    /// a Stop whose watcher runs late (after its statement ended, or before
    /// it started) interrupts nothing, whatever runs then.
    #[test]
    fn an_interrupt_reaches_only_its_own_statement() {
        let r = Arc::new(Running::default());
        let (a, b) = (r.ticket(), r.ticket());
        let hits = std::cell::Cell::new(0);
        r.interrupt_if(a, || hits.set(hits.get() + 1));
        assert_eq!(hits.get(), 0, "a hasn't started: nothing to interrupt");
        let held = r.start(a);
        r.interrupt_if(a, || hits.set(hits.get() + 1));
        r.interrupt_if(b, || hits.set(hits.get() + 10));
        assert_eq!(hits.get(), 1, "a running: only a's Stop reaches it");
        drop(held);
        let _b = r.start(b);
        r.interrupt_if(a, || hits.set(hits.get() + 100));
        assert_eq!(hits.get(), 1, "a's late Stop doesn't reach b");
    }

    /// A Stop that arrives as its statement ends (the run loop cutting a
    /// result at its memory cap) never stops the next statement.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_stop_never_reaches_the_next_statement() {
        let t = std::time::Duration::from_secs(10);
        let s = session().await;
        let rows = "with recursive c(x) as (select 1 union all select x+1 from c where x < 20000) select x from c";
        for _ in 0..50 {
            let stop = CancellationToken::new();
            let mut stream = s
                .execute(databrain_connector_core::Statement::internal(rows), ExecOptions { batch_size: 100, cancel: stop.clone(), ..Default::default() })
                .await
                .unwrap();
            // A batch is in: cut it here, as the run loop does, and read what is left.
            while let Some(ev) = tokio::time::timeout(t, stream.next()).await.expect("no hang") {
                if matches!(ev, Ok(StreamEvent::Batch(_))) {
                    break;
                }
            }
            stop.cancel();
            while tokio::time::timeout(t, stream.next()).await.expect("no hang").is_some() {}
            // The next statement runs to its end.
            let next = tokio::time::timeout(t, s.execute(databrain_connector_core::Statement::internal(rows), ExecOptions::default()).await.unwrap().collect())
                .await
                .expect("no hang");
            assert_eq!(next.expect("not stopped by the last one's Stop").num_rows(), 20000);
        }
    }

    #[tokio::test]
    async fn syntax_error_has_message() {
        let s = session().await;
        let err = s.execute(databrain_connector_core::Statement::internal("selec 1"), ExecOptions::default()).await.unwrap().collect().await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Query);
        assert!(err.message.contains("syntax error"), "{}", err.message);
    }

    #[tokio::test]
    async fn introspection() {
        let s = session().await;
        exec(s.as_ref(), "create table users(id integer primary key, email text not null)").await;
        exec(s.as_ref(), "create table orders(id integer primary key, user_id integer references users(id))").await;
        exec(s.as_ref(), "create view v_users as select email from users").await;
        let schemas = s.list_schemas().await.unwrap();
        assert!(schemas.iter().any(|x| x.name == "main" && x.is_default));
        let objs = s.list_objects("main").await.unwrap();
        assert_eq!(objs.len(), 3);
        assert!(schemas.iter().all(|x| x.catalog.is_none()));
        // Catalog search (default implementation: walks schemas).
        let hits = s.search_objects("USER", 10).await.unwrap();
        assert_eq!(hits.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), vec!["users", "v_users"]);
        assert_eq!(s.search_objects("main.ord", 10).await.unwrap()[0].name, "orders");
        assert!(s.search_objects("other.ord", 10).await.unwrap().is_empty());
        let o = s.describe("main", "orders").await.unwrap();
        assert_eq!(o.foreign_keys[0].ref_table, "users");
        assert_eq!(o.foreign_keys[0].columns, vec!["user_id"]);
        assert_eq!(s.schema_columns("main").await.unwrap().len(), 3);
        let d = s.describe("main", "users").await.unwrap();
        assert_eq!(d.columns.len(), 2);
        assert!(d.columns[0].is_primary_key);
        assert!(!d.columns[1].nullable);
        assert!(d.ddl.unwrap().contains("CREATE TABLE users"));
    }

    #[tokio::test]
    async fn foreign_keys_without_a_column_list_name_the_parent_key() {
        let s = session().await;
        exec(s.as_ref(), "create table customers(code text, region text, name text, primary key (region, code))").await;
        exec(s.as_ref(), "create table plain(id integer primary key)").await;
        exec(s.as_ref(), "create table orders(id integer primary key, r text, c text, p integer references plain, foreign key (r, c) references customers)")
            .await;
        let o = s.describe("main", "orders").await.unwrap();
        let fk = |t: &str| o.foreign_keys.iter().find(|f| f.ref_table == t).unwrap().clone();
        assert_eq!(fk("plain").ref_columns, vec!["id"]);
        assert_eq!(fk("customers").columns, vec!["r", "c"]);
        assert_eq!(fk("customers").ref_columns, vec!["region", "code"], "key order, not column order");
    }

    #[tokio::test]
    async fn read_only_blocks_writes() {
        let dir = std::env::temp_dir().join(format!("databrain-ro-{}.db", std::process::id()));
        let path = dir.to_string_lossy().to_string();
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute_batch("create table t(x int)").unwrap();
        }
        let mut c = cfg(&path);
        c.read_only = true;
        let creds = Arc::new(InlineCredentialSource::new(AuthMethod::None, None));
        let s = SqliteConnector.connect(&c, creds).await.unwrap();
        let err = s
            .execute(databrain_connector_core::Statement::internal("insert into t values (1)"), ExecOptions::default())
            .await
            .unwrap()
            .collect()
            .await
            .unwrap_err();
        assert!(err.message.to_lowercase().contains("readonly"), "{}", err.message);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn table_layout_lists_indexes() {
        let s = session().await;
        exec(&*s, "CREATE TABLE o (id INTEGER PRIMARY KEY, cust TEXT, day TEXT, email TEXT)").await;
        exec(&*s, "CREATE INDEX o_cust_day ON o (cust, day)").await;
        exec(&*s, "CREATE UNIQUE INDEX o_email ON o (lower(email))").await;
        let l = s.table_layout("main", "o").await.unwrap();
        assert_eq!(l.indexes[0].columns, vec!["id"]);
        assert!(l.indexes[0].primary);
        let cd = l.indexes.iter().find(|i| i.name == "o_cust_day").unwrap();
        assert_eq!(cd.columns, vec!["cust", "day"]);
        let em = l.indexes.iter().find(|i| i.name == "o_email").unwrap();
        assert!(em.unique);
        assert_eq!(em.columns, vec!["(expression)"]);
        assert_eq!(l.row_estimate, Some(0), "counted without statistics");
        exec(&*s, "INSERT INTO o (cust) VALUES ('a'), ('b'), ('c')").await;
        assert_eq!(s.table_layout("main", "o").await.unwrap().row_estimate, Some(3));
        exec(&*s, "ANALYZE").await;
        exec(&*s, "INSERT INTO o (cust) VALUES ('d')").await;
        assert_eq!(s.table_layout("main", "o").await.unwrap().row_estimate, Some(3), "ANALYZE's statistics when there are some");
        // A dot in the table's name is part of the name.
        exec(&*s, r#"CREATE TABLE "x.y" (a)"#).await;
        exec(&*s, r#"INSERT INTO "x.y" VALUES (1), (2)"#).await;
        assert_eq!(s.table_layout("main", "x.y").await.unwrap().row_estimate, Some(2));
    }
}
