//! One description of a table at a time, kept a short while: opening a
//! table from the explorer describes it twice (the tree's click loads its
//! columns, the double-click opens its tab), and each description is
//! several catalog queries (on Databricks and Snowflake, a warehouse's).
//! A second caller waits for the first and shares its answer; for
//! [`DESCRIBE_KEEP`] after, callers get it without asking the server.
//! Refresh asks again (`fresh`), and DDL run on the connection, a
//! reconnect or a disconnect forget its descriptions.

use super::*;

/// How long a description is reused.
pub const DESCRIBE_KEEP: Duration = Duration::from_secs(30);

type Key = (String, String, String);

/// A description in progress or kept, behind a lock its first caller holds
/// while it asks the server.
type Slot = Arc<tokio::sync::Mutex<Option<(Instant, ObjectDetail)>>>;

/// A combined query's part's column classes, by (connection, the part's SQL
/// with its parameters bound): pushdown asks for them only once.
type PartTypes = HashMap<(String, String), Vec<(String, crate::pushdown::TypeClass)>>;

/// Parts' column classes kept at most (an arbitrary one goes past it).
const PART_TYPES_KEEP: usize = 256;

#[derive(Default)]
pub(crate) struct DescribeCache {
    slots: Mutex<HashMap<Key, Slot>>,
    part_types: Mutex<PartTypes>,
    /// Entries past which old ones are dropped (doubles when they are all
    /// young, so the sweep isn't run on every call while indexing).
    prune_at: Mutex<usize>,
}

impl DescribeCache {
    fn slot(&self, key: Key) -> Slot {
        let mut g = self.slots.lock();
        let mut at = self.prune_at.lock();
        if g.len() > (*at).max(256) {
            // Old ones and ones never filled go; one being made stays.
            g.retain(|_, s| s.try_lock().map_or(true, |v| v.as_ref().is_some_and(|(t, _)| t.elapsed() < DESCRIBE_KEEP)));
            *at = (g.len() * 2).max(256);
        }
        g.entry(key).or_default().clone()
    }

    /// Forget a connection's descriptions (DDL ran, reconnect, disconnect).
    pub(crate) fn forget(&self, connection_id: &str) {
        self.slots.lock().retain(|(c, _, _), _| c != connection_id);
        self.part_types.lock().retain(|(c, _), _| c != connection_id);
    }

    pub(crate) fn part_types(&self, connection_id: &str, sql: &str) -> Option<Vec<(String, crate::pushdown::TypeClass)>> {
        self.part_types.lock().get(&(connection_id.to_string(), sql.to_string())).cloned()
    }

    pub(crate) fn drop_part_types(&self, connection_id: &str, sql: &str) {
        self.part_types.lock().remove(&(connection_id.to_string(), sql.to_string()));
    }

    pub(crate) fn keep_part_types(&self, connection_id: &str, sql: &str, types: Vec<(String, crate::pushdown::TypeClass)>) {
        let mut g = self.part_types.lock();
        if g.len() >= PART_TYPES_KEEP
            && let Some(k) = g.keys().next().cloned()
        {
            g.remove(&k);
        }
        g.insert((connection_id.to_string(), sql.to_string()), types);
    }
}

impl QueryEngine {
    /// [`Self::describe_fresh`], reusing a description made in the last
    /// [`DESCRIBE_KEEP`] or still being made.
    pub async fn describe(&self, connection_id: &str, schema: &str, name: &str) -> Result<ObjectDetail> {
        self.describe_with(connection_id, schema, name, false).await
    }

    /// The table described by the server now (Refresh).
    pub async fn describe_fresh(&self, connection_id: &str, schema: &str, name: &str) -> Result<ObjectDetail> {
        self.describe_with(connection_id, schema, name, true).await
    }

    async fn describe_with(&self, connection_id: &str, schema: &str, name: &str, fresh: bool) -> Result<ObjectDetail> {
        self.describe_reused(connection_id, schema, name, fresh).await.map(|(d, _)| d)
    }

    /// The description, and whether it was reused (not asked of the server
    /// by this call). Always asked anew: `fresh`, a table whose cached
    /// columns are stale (the explorer saw it change; a kept description
    /// would be the old one, and would be saved over the stale mark), and
    /// DuckDB's query outputs (`results.main`, which runs on other
    /// connections redefine).
    pub(crate) async fn describe_reused(&self, connection_id: &str, schema: &str, name: &str, fresh: bool) -> Result<(ObjectDetail, bool)> {
        // Marked stale, not merely uncached (that is any first description).
        let stale = || self.workspace.meta_table(connection_id, schema, name).ok().flatten().is_some_and(|t| t.stale);
        let fresh = fresh || schema == "results.main" || stale();
        let slot = self.describes.slot((connection_id.to_string(), schema.to_string(), name.to_string()));
        let mut held = slot.lock().await;
        if !fresh && let Some((_, d)) = held.as_ref().filter(|(at, _)| at.elapsed() < DESCRIBE_KEEP) {
            return Ok((d.clone(), true));
        }
        let (schema_s, name_s) = (schema.to_string(), name.to_string());
        let d = self
            .with_meta(connection_id, |s| {
                let (schema, name) = (schema_s.clone(), name_s.clone());
                async move { s.describe(&schema, &name).await }
            })
            .await;
        // An error isn't kept: the next caller asks again.
        *held = d.as_ref().ok().map(|d| (Instant::now(), d.clone()));
        d.map(|d| (d, false))
    }

    /// Forget the connection's table descriptions (see [`DescribeCache`]).
    pub fn forget_descriptions(&self, connection_id: &str) {
        self.describes.forget(connection_id);
    }

    /// The column names of a combined query's part as they were last read
    /// for pushdown (by connection and the part's SQL with its parameters
    /// bound), for completion in the query around the parts: never asks
    /// the server. Empty when none are kept.
    pub fn kept_part_columns(&self, connection_id: &str, sql: &str) -> Vec<String> {
        self.describes.part_types(connection_id, sql).map(|v| v.into_iter().map(|(n, _)| n).collect()).unwrap_or_default()
    }

    pub(crate) fn kept_part_types(&self, connection_id: &str, sql: &str) -> Option<Vec<(String, crate::pushdown::TypeClass)>> {
        self.describes.part_types(connection_id, sql)
    }

    pub(crate) fn keep_part_types(&self, connection_id: &str, sql: &str, types: Vec<(String, crate::pushdown::TypeClass)>) {
        self.describes.keep_part_types(connection_id, sql, types)
    }

    /// Something run on the connection may have changed its tables (DDL,
    /// a call or block, a COMMIT, a load that creates a table): its kept
    /// descriptions go, and the explorer cache's tables read until now
    /// count as stale (saved, so a restart or a description saved later
    /// from a read before it doesn't make them current), so neither the
    /// explorer nor a table tab shows them as current. The same for the
    /// other connections to the same database (another user, a read-only
    /// one, the same file).
    pub fn tables_may_have_changed(&self, connection_id: &str) {
        self.forget_changed_tables(connection_id);
        self.may_have_written(connection_id);
    }

    /// [`Self::tables_may_have_changed`] without the write mark, for a
    /// caller that holds one ([`Self::write_mark`]: a run's statements).
    pub(crate) fn forget_changed_tables(&self, connection_id: &str) {
        let ids = self.same_database(connection_id);
        for id in &ids {
            self.forget_descriptions(id);
        }
        let now = databrain_workspace::now_ms();
        if let Err(e) = self.workspace.meta_tables_may_have_changed(&ids, now) {
            tracing::warn!(error = %e, "could not mark cached tables stale");
        }
    }

    /// Something run on the connection may have written there (DML, DDL,
    /// a COMMIT, a connection's settings changed): a combined query's part
    /// read from its server before now isn't reused. The same for the
    /// other connections to that server ([`Self::same_server`]).
    pub fn may_have_written(&self, connection_id: &str) {
        let ids = self.same_server(connection_id);
        if let Err(e) = crate::blocking(|| self.workspace.mark_written(&ids)) {
            tracing::warn!(error = %e, "could not mark the connection written");
            self.unmarked.lock().extend(ids);
        }
    }

    /// A write goes on on the connection's server until the returned mark
    /// is dropped (however it ends): a part read from there before it, or
    /// while it goes on (a load committing batch by batch), isn't reused.
    pub(crate) fn write_mark(&self, connection_id: &str) -> WriteMark<'_> {
        let ids = self.same_server(connection_id);
        let open = match crate::blocking(|| self.workspace.begin_write(&ids, databrain_workspace::now_ms())) {
            Ok(open) => open,
            Err(e) => {
                tracing::warn!(error = %e, "could not mark the connection written");
                self.unmarked.lock().extend(ids.iter().cloned());
                Vec::new()
            }
        };
        WriteMark { engine: self, ids, open, renewed: databrain_workspace::now_ms() }
    }

    /// The connection's write count, kept with rows read from it now and
    /// compared when they would be reused ("Run the join only"): `None`
    /// while a write goes on there, when it can't be read, or when a mark
    /// couldn't be saved for it: such rows are never reused.
    pub(crate) fn write_seq(&self, connection_id: &str) -> Option<i64> {
        if self.unmarked.lock().iter().any(|id| id == connection_id || id == UNMARKED_ALL) {
            return None;
        }
        match crate::blocking(|| self.workspace.write_state(connection_id, databrain_workspace::now_ms())) {
            Ok((seq, false)) => Some(seq),
            _ => None,
        }
    }

    /// The connection and the others that point at the same database: the
    /// same kind, server (host and port) and database, or the same file.
    fn same_database(&self, connection_id: &str) -> Vec<String> {
        let all = crate::blocking(|| self.workspace.list_connections()).unwrap_or_default();
        let Some(me) = all.iter().find(|p| p.id == connection_id) else { return vec![connection_id.to_string()] };
        let target = |c: &databrain_connector_core::ConnectionConfig| (c.kind, c.host.clone(), c.port, c.database.clone(), c.file_path.clone());
        let mine = target(&me.config);
        let known = mine.1.is_some() || mine.4.is_some();
        all.iter().filter(|p| p.id == connection_id || (known && target(&p.config) == mine)).map(|p| p.id.clone()).collect()
    }

    /// The connection and the others whose data a statement on it may
    /// write ([`server_of`]): a statement can name another database of
    /// its server (MySQL `crm.t`, SQL Server's three-part names).
    fn same_server(&self, connection_id: &str) -> Vec<String> {
        let all = match crate::blocking(|| self.workspace.list_connections()) {
            Ok(all) => all,
            Err(e) => {
                // Which others share its server can't be told: none is reused.
                tracing::warn!(error = %e, "could not list the connections to mark written");
                self.unmarked.lock().insert(UNMARKED_ALL.to_string());
                return vec![connection_id.to_string()];
            }
        };
        let mine = all.iter().find(|p| p.id == connection_id).and_then(|p| server_of(&p.config));
        let mut ids: Vec<String> = all.iter().filter(|p| mine.is_some() && server_of(&p.config) == mine).map(|p| p.id.clone()).collect();
        if !ids.iter().any(|id| id == connection_id) {
            ids.push(connection_id.to_string());
        }
        ids
    }
}

/// In [`QueryEngine::unmarked`](crate::QueryEngine): every connection
/// (the connections couldn't be listed to mark a write).
const UNMARKED_ALL: &str = "*";

/// Where a connection's data is, for write marks: its file, its server's
/// host (any port, database or user), its Snowflake account; every
/// BigQuery connection is one (a statement may write to any project it
/// can reach, whatever the billing project); `None` when not known (only
/// the connection itself counts). Two connections that may share data must
/// answer the same; ones that don't may too (fewer parts reused, never a
/// stale one). The port is left out on purpose: a pooler and the server
/// it fronts (6432 and 5432) are one database.
fn server_of(c: &databrain_connector_core::ConnectionConfig) -> Option<String> {
    use databrain_connector_core::ConnectorKind;
    let given = |v: Option<&String>| v.map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty());
    match c.kind {
        ConnectorKind::Bigquery => return Some("bigquery".into()),
        // As the connector reads it: the account, else the host, without
        // the scheme and domain (`xy123`, `https://xy123.snowflakecomputing.com/`).
        ConnectorKind::Snowflake => {
            let account = given(c.options.get("account")).or_else(|| given(c.host.as_ref()))?;
            let account = account.trim_start_matches("https://").trim_end_matches('/').trim_end_matches(".snowflakecomputing.com");
            return Some(format!("snowflake:{account}"));
        }
        _ => {}
    }
    if let Some(f) = c.file_path.as_ref().map(|f| f.trim()).filter(|f| !f.is_empty()) {
        return Some(format!("file:{f}"));
    }
    given(c.host.as_ref()).map(|h| format!("host:{h}"))
}

/// A write going on on a connection's server ([`QueryEngine::write_mark`]):
/// ended when dropped.
pub(crate) struct WriteMark<'e> {
    engine: &'e QueryEngine,
    ids: Vec<String>,
    open: Vec<i64>,
    /// When it last said it still goes on (ms).
    renewed: i64,
}

/// How often a long write says it still goes on ([`WriteMark::renew`]),
/// well inside [`databrain_workspace::meta_cache::OPEN_WRITE_TTL_MS`].
const RENEW_MS: i64 = 30 * 60 * 1000;

impl WriteMark<'_> {
    /// Still going on (a run's next statement): said again every
    /// [`RENEW_MS`], so a write longer than the TTL still counts.
    pub(crate) fn renew(&mut self) {
        let now = databrain_workspace::now_ms();
        if self.open.is_empty() || now - self.renewed < RENEW_MS {
            return;
        }
        self.renewed = now;
        if let Err(e) = crate::blocking(|| self.engine.workspace.renew_write(&self.open, now)) {
            tracing::warn!(error = %e, "could not mark the connection written");
            self.engine.unmarked.lock().extend(self.ids.iter().cloned());
        }
    }
}

impl Drop for WriteMark<'_> {
    fn drop(&mut self) {
        if let Err(e) = crate::blocking(|| self.engine.workspace.end_write(&self.ids, &self.open)) {
            tracing::warn!(error = %e, "could not mark the connection written");
            self.engine.unmarked.lock().extend(self.ids.iter().cloned());
        }
    }
}

#[cfg(test)]
mod tests {
    use databrain_auth::AuthMethod;
    use databrain_connector_core::{ConnectionConfig, ConnectorKind};

    use super::server_of;

    fn cfg(kind: ConnectorKind, f: impl FnOnce(&mut ConnectionConfig)) -> ConnectionConfig {
        let mut c = ConnectionConfig::new(kind, AuthMethod::None);
        f(&mut c);
        c
    }

    /// Connections that may share data are one server for write marks:
    /// another database or port of a host, any two BigQuery connections, a
    /// Snowflake account. Unknown ones are only themselves.
    #[test]
    fn writes_count_for_every_connection_to_the_server() {
        let pg = |db: &str, port: u16| {
            cfg(ConnectorKind::Postgres, |c| (c.host, c.port, c.database) = (Some("DB.example.com ".into()), Some(port), Some(db.into())))
        };
        assert_eq!(server_of(&pg("sales", 5432)), server_of(&pg("crm", 5433)));
        assert_ne!(server_of(&pg("sales", 5432)), server_of(&cfg(ConnectorKind::Postgres, |c| c.host = Some("other".into()))));
        // Every BigQuery connection: a statement may write to any project it reaches.
        let bq = |project: &str| cfg(ConnectorKind::Bigquery, |c| _ = c.options.insert("project".into(), project.into()));
        assert_eq!(server_of(&bq("acme")), server_of(&bq("other")));
        assert!(server_of(&bq("acme")).is_some());
        // A Snowflake account as written in either field or form.
        let sf = |f: fn(&mut ConnectionConfig)| server_of(&cfg(ConnectorKind::Snowflake, f));
        let by_account = sf(|c| _ = c.options.insert("account".into(), "XY123".into()));
        assert_eq!(by_account.as_deref(), Some("snowflake:xy123"));
        assert_eq!(sf(|c| c.host = Some("https://xy123.snowflakecomputing.com/".into())), by_account);
        assert_ne!(sf(|c| _ = c.options.insert("account".into(), "other".into())), by_account);
        let file = |p: &str| cfg(ConnectorKind::Sqlite, |c| c.file_path = Some(p.into()));
        assert_eq!(server_of(&file("/d/a.db")), server_of(&file("/d/a.db")));
        assert_ne!(server_of(&file("/d/a.db")), server_of(&file("/d/b.db")));
        assert_eq!(server_of(&cfg(ConnectorKind::Duckdb, |_| {})), None);
    }
}
