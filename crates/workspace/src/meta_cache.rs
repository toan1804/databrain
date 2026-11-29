//! Metadata cache: every catalog/schema list, table list, search result and
//! column list the app fetches (explorer, ⌘P, completion) is kept here, so
//! the explorer shows at once (and offline), and completion and search answer
//! locally — across restarts, without the AI knowledge index.
//!
//! - Complete listings (`listed_at`) replace a schema's rows; searches only add.
//! - Object versions ([`Session::object_versions`]) let a changed schema be
//!   refreshed table by table: [`Workspace::meta_apply_changes`].
//! - Columns of tables whose version changed are marked stale (still shown,
//!   fetched again when opened).
//!
//! [`Session::object_versions`]: databrain_connector_core::Session::object_versions

use std::collections::{HashMap, HashSet};

use databrain_connector_core::{CatalogInfo, ColumnInfo, ConnectionConfig, DbObject, ForeignKey, ObjectKind, SchemaInfo, TableColumns, version_key};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use crate::{Result, Workspace, now_ms};

fn kind_str(k: ObjectKind) -> String {
    k.as_str().to_string()
}

fn parse_kind(s: &str) -> ObjectKind {
    serde_json::from_value(serde_json::Value::String(s.to_string())).unwrap_or(ObjectKind::Other)
}

/// A complete cached listing of a schema.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct CachedListing {
    pub objects: Vec<DbObject>,
    /// When it was listed (ms).
    #[ts(as = "f64")]
    pub listed_at: i64,
}

/// A table's cached whole description ([`Workspace::meta_described`]).
#[derive(Debug, Clone)]
pub struct DescribedTable {
    pub object: DbObject,
    pub columns: Vec<ColumnInfo>,
    pub foreign_keys: Vec<ForeignKey>,
}

/// What DataBrain knows of a table without asking the database: the newer
/// of the explorer cache and the AI index ([`Workspace::meta_table`]).
#[derive(Debug, Clone, PartialEq)]
pub struct CachedTable {
    /// `table`, `view`… when known (the index, or the explorer's listing).
    pub kind: Option<String>,
    pub columns: Vec<ColumnInfo>,
    /// `None`: not known (cached before foreign keys were kept, or from a
    /// source without them); `Some(empty)`: the table has none.
    pub foreign_keys: Option<Vec<ForeignKey>>,
    /// The table changed since (or may have): use it, but read it again.
    pub stale: bool,
}

/// Cached columns of a table; `stale` = its definition changed since (or
/// may have): show them, but describe again when online.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct CachedColumns {
    pub columns: Vec<ColumnInfo>,
    pub stale: bool,
}

/// What a connection's explorer cache holds.
#[derive(Debug, Clone, Default, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct ExplorerCacheState {
    /// Last time the cache was checked against the server (ms).
    #[ts(as = "Option<f64>")]
    pub checked_at: Option<i64>,
    #[ts(as = "Option<f64>")]
    pub catalogs_at: Option<i64>,
    #[ts(as = "Option<f64>")]
    pub schemas_at: Option<i64>,
    #[ts(as = "f64")]
    pub listed_schemas: i64,
}

/// Which server a connection points at (kind, address, database, user,
/// options, SSH hop). A change makes the cached explorer meaningless.
/// Settings key: the connection moved; its next index asks first.
pub(crate) fn index_ask_key(connection_id: &str) -> String {
    format!("ai_index_ask.{connection_id}")
}

/// Options that say how a connection reaches its server or runs there (the
/// compute it uses, how results come back, the driver, TLS, a one-time
/// passcode), not which server, database or user it is: changing one keeps
/// the cached explorer, the AI's tables and its scope. Every other option
/// counts as part of what the connection points at, so one a connector
/// adds later clears them until it is listed here.
const SAME_SERVER_OPTIONS: &[&str] = &[
    "warehouse",
    "warehouse_id",
    "cluster_id",
    "http_path",
    "fetch_parallel",
    "result_transfer",
    "maximum_bytes_billed",
    "passcode",
    "tls",
    "trust_cert",
    "driver",
    "client_lib_dir",
];

fn identity(cfg: &ConnectionConfig) -> String {
    // Session handling (timeouts) doesn't change what the connection points at.
    let options: std::collections::BTreeMap<&String, &String> = cfg
        .options
        .iter()
        .filter(|(k, _)| !databrain_connector_core::SESSION_OPTIONS.contains(&k.as_str()) && !SAME_SERVER_OPTIONS.contains(&k.as_str()))
        .collect();
    let mut v = serde_json::json!({
        "kind": cfg.kind, "host": cfg.host, "port": cfg.port, "database": cfg.database,
        "file": cfg.file_path, "auth": cfg.auth, "options": options,
    });
    if let Some(ssh) = &cfg.ssh {
        v["ssh"] = serde_json::json!([ssh.host, ssh.port, ssh.user]);
    }
    v.to_string()
}

/// Columns cached in a schema the explorer never listed in full (seen by
/// completion, lineage, grid edits or search) are never checked by a schema
/// refresh: after this long they count as stale and are read again when
/// shown online.
pub const UNLISTED_COLUMNS_TTL_MS: i64 = 24 * 60 * 60 * 1000;

/// A write begun ([`Workspace::begin_write`]) and not ended after this long
/// was left by a process that stopped in it: it no longer counts as going on.
pub const OPEN_WRITE_TTL_MS: i64 = 6 * 60 * 60 * 1000;

/// Move each connection's write count on ([`Workspace::mark_written`]).
fn bump_writes(tx: &rusqlite::Transaction<'_>, connection_ids: &[String]) -> Result<()> {
    let mut st = tx.prepare_cached("INSERT INTO conn_writes (connection_id, seq) VALUES (?1, 1) ON CONFLICT (connection_id) DO UPDATE SET seq = seq + 1")?;
    for id in connection_ids {
        st.execute(params![id])?;
    }
    Ok(())
}

/// SQL: `m` (a `meta_columns` row) may be out of date.
/// `?4` is the cut-off: `now_ms() - UNLISTED_COLUMNS_TTL_MS`.
/// Also stale: read no later than DataBrain last ran something that may
/// have changed the connection's tables (`meta_tables_changed`).
const STALE_SQL: &str = "(m.stale \
     OR m.seen_at <= coalesce((SELECT t.changed_at FROM meta_tables_changed t WHERE t.connection_id = m.connection_id), -1) \
     OR (m.seen_at < ?4 AND NOT EXISTS (SELECT 1 FROM meta_schemas s WHERE s.connection_id = m.connection_id \
     AND s.schema_name = m.schema_name AND s.listed_at IS NOT NULL)))";

impl Workspace {
    /// A complete listing of `schema` (explorer): replaces its cached objects.
    pub fn meta_put_schema(&self, connection_id: &str, schema: &str, objects: &[DbObject]) -> Result<()> {
        self.meta_put_listing(connection_id, schema, objects, None, None)
    }

    /// A complete listing with the objects' versions (when the engine has
    /// them) and the schema fingerprint it was read at (when known). Columns
    /// of objects whose version changed, or of every object when versions
    /// are unknown and the fingerprint is not the same, become stale; columns
    /// of objects that are gone are dropped.
    pub fn meta_put_listing(
        &self,
        connection_id: &str,
        schema: &str,
        objects: &[DbObject],
        versions: Option<&HashMap<String, String>>,
        fingerprint: Option<&str>,
    ) -> Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let old_fp: Option<String> = tx
            .query_row("SELECT listed_fp FROM meta_schemas WHERE connection_id = ?1 AND schema_name = ?2", params![connection_id, schema], |r| r.get(0))
            .optional()?
            .flatten();
        let old_versions = Self::versions_tx(&tx, connection_id, schema)?;
        // A listing with tables answers for every table of the schema; one
        // without any may be a server that shows this user nothing: what
        // the AI may use is kept (see `keep_tx`).
        let answered = objects.iter().any(|o| o.kind.is_relation());
        if !answered {
            Self::keep_tx(&tx, connection_id, Some(schema))?;
        }
        tx.execute("DELETE FROM meta_objects WHERE connection_id = ?1 AND schema_name = ?2", params![connection_id, schema])?;
        Self::meta_insert(&tx, connection_id, objects, versions)?;
        let names: HashSet<&str> = objects.iter().map(|o| o.name.as_str()).collect();
        let same_fp = fingerprint.is_some() && old_fp.as_deref() == fingerprint;
        let changed: Vec<&str> = match versions {
            _ if same_fp => vec![],
            Some(v) if !old_versions.is_empty() => objects
                .iter()
                .filter(|o| {
                    let k = version_key(o.kind, &o.name);
                    old_versions.get(&k) != v.get(&k)
                })
                .map(|o| o.name.as_str())
                .collect(),
            _ => objects.iter().map(|o| o.name.as_str()).collect(),
        };
        Self::columns_changed(&tx, connection_id, schema, &changed, &names)?;
        Self::mark_listed(&tx, connection_id, schema, fingerprint)?;
        if answered {
            Self::kept_answered_tx(&tx, connection_id, schema)?;
        }
        Self::ai_refresh_tx(&tx, connection_id, Some(schema))?;
        tx.commit()?;
        Ok(())
    }

    /// Incremental refresh of a listed schema: `upserts` are the new and
    /// changed objects (complete rows), `removed` the `kind:name` keys that
    /// are gone, `versions` every object's version now.
    pub fn meta_apply_changes(
        &self,
        connection_id: &str,
        schema: &str,
        upserts: &[DbObject],
        removed: &[String],
        versions: &HashMap<String, String>,
        fingerprint: Option<&str>,
    ) -> Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        // As a listing: versions that name tables answer for the schema;
        // none left is kept for the AI.
        let answered = versions.keys().any(|k| k.split_once(':').is_some_and(|(kind, _)| parse_kind(kind).is_relation()));
        if !answered {
            Self::keep_tx(&tx, connection_id, Some(schema))?;
        }
        {
            let mut del = tx.prepare_cached("DELETE FROM meta_objects WHERE connection_id = ?1 AND schema_name = ?2 AND kind = ?3 AND name = ?4")?;
            for k in removed.iter().chain(upserts.iter().map(|o| version_key(o.kind, &o.name)).collect::<Vec<_>>().iter()) {
                if let Some((kind, name)) = k.split_once(':') {
                    del.execute(params![connection_id, schema, kind, name])?;
                }
            }
        }
        Self::meta_insert(&tx, connection_id, upserts, Some(versions))?;
        // Versions of untouched objects stay; refresh them anyway (cheap) in
        // case a search hit had added one without a version.
        {
            let mut up = tx.prepare_cached("UPDATE meta_objects SET version = ?5 WHERE connection_id = ?1 AND schema_name = ?2 AND kind = ?3 AND name = ?4")?;
            for (k, v) in versions {
                if let Some((kind, name)) = k.split_once(':') {
                    up.execute(params![connection_id, schema, kind, name, v])?;
                }
            }
        }
        let names: HashSet<String> = {
            let mut st = tx.prepare_cached("SELECT name FROM meta_objects WHERE connection_id = ?1 AND schema_name = ?2")?;
            st.query_map(params![connection_id, schema], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?
        };
        let changed: Vec<&str> = upserts.iter().map(|o| o.name.as_str()).collect();
        Self::columns_changed(&tx, connection_id, schema, &changed, &names.iter().map(String::as_str).collect())?;
        Self::mark_listed(&tx, connection_id, schema, fingerprint)?;
        if answered {
            Self::kept_answered_tx(&tx, connection_id, schema)?;
        }
        Self::ai_refresh_tx(&tx, connection_id, Some(schema))?;
        tx.commit()?;
        Ok(())
    }

    /// Mark columns of `changed` tables stale; drop columns of tables not in `present`.
    fn columns_changed(tx: &rusqlite::Transaction<'_>, connection_id: &str, schema: &str, changed: &[&str], present: &HashSet<&str>) -> Result<()> {
        let mut stale = tx.prepare_cached("UPDATE meta_columns SET stale = 1 WHERE connection_id = ?1 AND schema_name = ?2 AND table_name = ?3")?;
        for n in changed {
            stale.execute(params![connection_id, schema, n])?;
        }
        let cached: Vec<String> = {
            let mut st = tx.prepare_cached("SELECT table_name FROM meta_columns WHERE connection_id = ?1 AND schema_name = ?2")?;
            st.query_map(params![connection_id, schema], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        let mut del = tx.prepare_cached("DELETE FROM meta_columns WHERE connection_id = ?1 AND schema_name = ?2 AND table_name = ?3")?;
        let mut lost = false;
        for t in cached.iter().filter(|t| !present.contains(t.as_str())) {
            del.execute(params![connection_id, schema, t])?;
            lost = true;
        }
        if lost {
            Self::index_unread_tx(tx, connection_id, Some(schema))?;
        }
        Ok(())
    }

    /// Columns an index run read are gone from the cache (`schema`, or the
    /// whole connection): the fingerprint the run left no longer says the
    /// schema is read, so the next run reads it again instead of skipping
    /// it as unchanged.
    pub(crate) fn index_unread_tx(tx: &rusqlite::Transaction<'_>, connection_id: &str, schema: Option<&str>) -> Result<()> {
        tx.execute("DELETE FROM kn_schema_state WHERE connection_id = ?1 AND (?2 IS NULL OR schema_name = ?2)", params![connection_id, schema])?;
        Ok(())
    }

    fn mark_listed(tx: &rusqlite::Transaction<'_>, connection_id: &str, schema: &str, fingerprint: Option<&str>) -> Result<()> {
        // A schema seen only through its objects (search) is added without a
        // catalog list position; listing it does not make its catalog complete.
        tx.execute(
            "INSERT INTO meta_schemas (connection_id, schema_name, catalog, is_default, pos, listed_at, listed_fp) VALUES (?1, ?2, NULL, 0, 1000000000, ?3, ?4) \
             ON CONFLICT (connection_id, schema_name) DO UPDATE SET listed_at = excluded.listed_at, listed_fp = excluded.listed_fp",
            params![connection_id, schema, now_ms(), fingerprint],
        )?;
        Ok(())
    }

    /// Objects seen in a search (partial): added or refreshed.
    pub fn meta_add_objects(&self, connection_id: &str, objects: &[DbObject]) -> Result<()> {
        if objects.is_empty() {
            return Ok(());
        }
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        Self::meta_insert(&tx, connection_id, objects, None)?;
        let schemas: HashSet<&str> = objects.iter().map(|o| o.schema.as_str()).collect();
        for s in schemas {
            Self::ai_refresh_tx(&tx, connection_id, Some(s))?;
        }
        tx.commit()?;
        Ok(())
    }

    fn meta_insert(tx: &rusqlite::Transaction<'_>, connection_id: &str, objects: &[DbObject], versions: Option<&HashMap<String, String>>) -> Result<()> {
        let now = now_ms();
        let mut st = tx.prepare_cached(
            "INSERT INTO meta_objects (connection_id, schema_name, name, kind, comment, row_estimate, seen_at, version) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT (connection_id, schema_name, kind, name) DO UPDATE SET comment = excluded.comment, \
             row_estimate = coalesce(excluded.row_estimate, row_estimate), seen_at = excluded.seen_at, version = coalesce(excluded.version, version)",
        )?;
        for o in objects {
            let v = versions.and_then(|m| m.get(&version_key(o.kind, &o.name)));
            st.execute(params![connection_id, o.schema, o.name, kind_str(o.kind), o.comment, o.row_estimate, now, v])?;
        }
        Ok(())
    }

    fn versions_tx(c: &rusqlite::Connection, connection_id: &str, schema: &str) -> Result<HashMap<String, String>> {
        let mut st = c.prepare_cached("SELECT kind, name, version FROM meta_objects WHERE connection_id = ?1 AND schema_name = ?2 AND version IS NOT NULL")?;
        let rows = st
            .query_map(params![connection_id, schema], |r| Ok((format!("{}:{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?), r.get::<_, String>(2)?)))?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        Ok(rows)
    }

    /// Cached `kind:name` → version of a schema's objects (those that have one).
    pub fn meta_versions(&self, connection_id: &str, schema: &str) -> Result<HashMap<String, String>> {
        Self::versions_tx(&self.conn.lock(), connection_id, schema)
    }

    /// The complete cached listing of `schema`, or `None` if it was never listed.
    pub fn meta_listing(&self, connection_id: &str, schema: &str) -> Result<Option<CachedListing>> {
        let c = self.conn.lock();
        let listed_at: Option<i64> = c
            .query_row("SELECT listed_at FROM meta_schemas WHERE connection_id = ?1 AND schema_name = ?2", params![connection_id, schema], |r| r.get(0))
            .optional()?
            .flatten();
        let Some(listed_at) = listed_at else { return Ok(None) };
        let mut st =
            c.prepare_cached("SELECT name, kind, comment, row_estimate FROM meta_objects WHERE connection_id = ?1 AND schema_name = ?2 ORDER BY name")?;
        let objects = st
            .query_map(params![connection_id, schema], |r| {
                Ok(DbObject {
                    schema: schema.to_string(),
                    name: r.get(0)?,
                    kind: parse_kind(&r.get::<_, String>(1)?),
                    comment: r.get(2)?,
                    row_estimate: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(CachedListing { objects, listed_at }))
    }

    /// Listed schemas and the fingerprint each was listed at (if known).
    pub fn meta_listed_schemas(&self, connection_id: &str) -> Result<Vec<(String, Option<String>)>> {
        let c = self.conn.lock();
        let mut st =
            c.prepare_cached("SELECT schema_name, listed_fp FROM meta_schemas WHERE connection_id = ?1 AND listed_at IS NOT NULL ORDER BY pos, schema_name")?;
        let rows = st.query_map([connection_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The schema is unchanged at `fingerprint`: remember it (and when it was checked).
    pub fn meta_set_listed_fp(&self, connection_id: &str, schema: &str, fingerprint: &str) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE meta_schemas SET listed_fp = ?3 WHERE connection_id = ?1 AND schema_name = ?2 AND listed_at IS NOT NULL",
            params![connection_id, schema, fingerprint],
        )?;
        Ok(())
    }

    /// Forget a schema's listing (it is gone).
    pub fn meta_drop_schema(&self, connection_id: &str, schema: &str) -> Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        Self::drop_schema_tx(&tx, connection_id, schema)?;
        tx.commit()?;
        Ok(())
    }

    fn drop_schema_tx(tx: &rusqlite::Transaction<'_>, connection_id: &str, schema: &str) -> Result<()> {
        // The list it is missing from says nothing of its tables: what the
        // AI may use of them is kept (see `keep_tx`).
        Self::keep_tx(tx, connection_id, Some(schema))?;
        for t in ["meta_objects", "meta_columns", "meta_schemas"] {
            tx.execute(&format!("DELETE FROM {t} WHERE connection_id = ?1 AND schema_name = ?2"), params![connection_id, schema])?;
        }
        // Nothing an index run read is left there.
        Self::index_unread_tx(tx, connection_id, Some(schema))?;
        Self::ai_refresh_tx(tx, connection_id, Some(schema))?;
        Ok(())
    }

    // ------------------------------------------------------------ catalogs / schemas

    /// Cached catalogs (three-level engines), `None` if never listed.
    pub fn meta_catalogs(&self, connection_id: &str) -> Result<Option<Vec<CatalogInfo>>> {
        let c = self.conn.lock();
        let at: Option<i64> =
            c.query_row("SELECT catalogs_at FROM meta_conn_state WHERE connection_id = ?1", [connection_id], |r| r.get(0)).optional()?.flatten();
        if at.is_none() {
            return Ok(None);
        }
        let mut st = c.prepare_cached("SELECT name, is_default FROM meta_catalogs WHERE connection_id = ?1 ORDER BY pos")?;
        let rows = st.query_map([connection_id], |r| Ok(CatalogInfo { name: r.get(0)?, is_default: r.get(1)? }))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(rows))
    }

    /// A complete catalog list: replaces the cached one; schemas (and their
    /// objects) of catalogs that are gone are dropped.
    pub fn meta_put_catalogs(&self, connection_id: &str, catalogs: &[CatalogInfo]) -> Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let keep: HashSet<&str> = catalogs.iter().map(|c| c.name.as_str()).collect();
        let old: Vec<String> = {
            let mut st = tx.prepare_cached("SELECT name FROM meta_catalogs WHERE connection_id = ?1")?;
            st.query_map([connection_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        for gone in old.iter().filter(|n| !keep.contains(n.as_str())) {
            let schemas: Vec<String> = {
                let mut st = tx.prepare_cached("SELECT schema_name FROM meta_schemas WHERE connection_id = ?1 AND catalog = ?2")?;
                st.query_map(params![connection_id, gone], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            for s in schemas {
                Self::drop_schema_tx(&tx, connection_id, &s)?;
            }
            tx.execute("DELETE FROM meta_catalogs WHERE connection_id = ?1 AND name = ?2", params![connection_id, gone])?;
        }
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO meta_catalogs (connection_id, name, is_default, pos) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (connection_id, name) DO UPDATE SET is_default = excluded.is_default, pos = excluded.pos",
            )?;
            for (i, cat) in catalogs.iter().enumerate() {
                st.execute(params![connection_id, cat.name, cat.is_default, i as i64])?;
            }
        }
        Self::state_set(&tx, connection_id, "catalogs_at")?;
        tx.commit()?;
        Ok(())
    }

    /// Cached schemas: every schema (`catalog = None`) or one catalog's.
    /// `None` when that list was never listed completely.
    pub fn meta_schemas(&self, connection_id: &str, catalog: Option<&str>) -> Result<Option<Vec<SchemaInfo>>> {
        let c = self.conn.lock();
        let at: Option<i64> = match catalog {
            None => c.query_row("SELECT schemas_at FROM meta_conn_state WHERE connection_id = ?1", [connection_id], |r| r.get(0)).optional()?.flatten(),
            Some(cat) => c
                .query_row("SELECT schemas_at FROM meta_catalogs WHERE connection_id = ?1 AND name = ?2", params![connection_id, cat], |r| r.get(0))
                .optional()?
                .flatten(),
        };
        if at.is_none() {
            return Ok(None);
        }
        let mut st = c.prepare_cached(
            "SELECT schema_name, is_default, catalog FROM meta_schemas WHERE connection_id = ?1 AND pos < 1000000000 \
             AND (?2 IS NULL OR catalog = ?2) ORDER BY pos",
        )?;
        let rows = st
            .query_map(params![connection_id, catalog], |r| Ok(SchemaInfo { name: r.get(0)?, is_default: r.get(1)?, catalog: r.get(2)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(rows))
    }

    /// A complete schema list (all, or one catalog's): replaces it; schemas
    /// that are gone lose their cached objects and columns. Listings of the
    /// schemas that stay are kept.
    pub fn meta_put_schemas(&self, connection_id: &str, catalog: Option<&str>, schemas: &[SchemaInfo]) -> Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let keep: HashSet<&str> = schemas.iter().map(|s| s.name.as_str()).collect();
        let old: Vec<String> = {
            let mut st =
                tx.prepare_cached("SELECT schema_name FROM meta_schemas WHERE connection_id = ?1 AND pos < 1000000000 AND (?2 IS NULL OR catalog = ?2)")?;
            st.query_map(params![connection_id, catalog], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        for gone in old.iter().filter(|n| !keep.contains(n.as_str())) {
            Self::drop_schema_tx(&tx, connection_id, gone)?;
        }
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO meta_schemas (connection_id, schema_name, catalog, is_default, pos) VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (connection_id, schema_name) DO UPDATE SET catalog = excluded.catalog, is_default = excluded.is_default, pos = excluded.pos",
            )?;
            for (i, s) in schemas.iter().enumerate() {
                st.execute(params![connection_id, s.name, s.catalog, s.is_default, i as i64])?;
            }
        }
        let now = now_ms();
        match catalog {
            None => {
                Self::state_set(&tx, connection_id, "schemas_at")?;
                // Every catalog's list is complete too.
                let cats: HashSet<&str> = schemas.iter().filter_map(|s| s.catalog.as_deref()).collect();
                for cat in cats {
                    tx.execute("UPDATE meta_catalogs SET schemas_at = ?3 WHERE connection_id = ?1 AND name = ?2", params![connection_id, cat, now])?;
                }
            }
            Some(cat) => {
                tx.execute(
                    "INSERT INTO meta_catalogs (connection_id, name, is_default, pos, schemas_at) VALUES (?1, ?2, 0, 1000000000, ?3) \
                     ON CONFLICT (connection_id, name) DO UPDATE SET schemas_at = excluded.schemas_at",
                    params![connection_id, cat, now],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Catalogs whose schema list is cached.
    pub fn meta_listed_catalogs(&self, connection_id: &str) -> Result<Vec<String>> {
        let c = self.conn.lock();
        let mut st = c.prepare_cached("SELECT name FROM meta_catalogs WHERE connection_id = ?1 AND schemas_at IS NOT NULL ORDER BY pos")?;
        let rows = st.query_map([connection_id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn state_set(tx: &rusqlite::Transaction<'_>, connection_id: &str, column: &str) -> Result<()> {
        tx.execute(
            &format!(
                "INSERT INTO meta_conn_state (connection_id, {column}) VALUES (?1, ?2) ON CONFLICT (connection_id) DO UPDATE SET {column} = excluded.{column}"
            ),
            params![connection_id, now_ms()],
        )?;
        Ok(())
    }

    /// The cache was just checked against the server.
    pub fn meta_touch_checked(&self, connection_id: &str) -> Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        Self::state_set(&tx, connection_id, "checked_at")?;
        tx.commit()?;
        Ok(())
    }

    pub fn meta_state(&self, connection_id: &str) -> Result<ExplorerCacheState> {
        let c = self.conn.lock();
        let mut s: ExplorerCacheState = c
            .query_row("SELECT checked_at, catalogs_at, schemas_at FROM meta_conn_state WHERE connection_id = ?1", [connection_id], |r| {
                Ok(ExplorerCacheState { checked_at: r.get(0)?, catalogs_at: r.get(1)?, schemas_at: r.get(2)?, listed_schemas: 0 })
            })
            .optional()?
            .unwrap_or_default();
        s.listed_schemas =
            c.query_row("SELECT count(*) FROM meta_schemas WHERE connection_id = ?1 AND listed_at IS NOT NULL", [connection_id], |r| r.get(0))?;
        Ok(s)
    }

    /// Clear the cache when the connection now points at another server/user,
    /// the AI's index of its objects, and what the AI may use there (its
    /// scope): rules chosen for the old server's schemas would otherwise
    /// allow same-named schemas of the new one, which the user never chose.
    /// Notes and learned joins are the user's and stay. One transaction.
    /// Whether anything was cleared.
    pub fn meta_check_identity(&self, connection_id: &str, cfg: &ConnectionConfig) -> Result<bool> {
        let id = identity(cfg);
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let old: Option<Option<String>> =
            tx.query_row("SELECT identity FROM meta_conn_state WHERE connection_id = ?1", [connection_id], |r| r.get(0)).optional()?;
        let moved = match old.flatten() {
            Some(o) if o == id => return Ok(false),
            // Cached before identities were recorded: assume it is the same server.
            None => false,
            Some(_) => {
                Self::meta_clear_tx(&tx, connection_id, false)?;
                Self::kn_clear_tx(&tx, connection_id)?;
                tx.execute("DELETE FROM ai_scope WHERE connection_id = ?1", [connection_id])?;
                // The schemas chosen for indexing too: the next "Index for
                // AI" would read them (and allow each again) without asking.
                // It asks: until the user chooses, an index run is refused.
                let policy: Option<Option<String>> =
                    tx.query_row("SELECT ai_policy_json FROM connections WHERE id = ?1", [connection_id], |r| r.get(0)).optional()?;
                if let Some(mut p) = policy.flatten().and_then(|j| serde_json::from_str::<crate::AiPolicy>(&j).ok())
                    && !p.index_schemas.is_empty()
                {
                    p.index_schemas.clear();
                    tx.execute("UPDATE connections SET ai_policy_json = ?2 WHERE id = ?1", params![connection_id, serde_json::to_string(&p)?])?;
                }
                tx.execute(
                    "INSERT INTO settings (key, value_json) VALUES (?1, 'true') ON CONFLICT (key) DO UPDATE SET value_json = excluded.value_json",
                    [index_ask_key(connection_id)],
                )?;
                true
            }
        };
        tx.execute(
            "INSERT INTO meta_conn_state (connection_id, identity) VALUES (?1, ?2) ON CONFLICT (connection_id) DO UPDATE SET identity = excluded.identity",
            params![connection_id, id],
        )?;
        tx.commit()?;
        Ok(moved)
    }

    /// The connection moved to another server since its index scope was
    /// chosen ([`Self::meta_check_identity`]): an index run must wait for
    /// the user to choose what the AI may use there.
    pub fn ai_index_must_choose(&self, connection_id: &str) -> bool {
        self.get_setting(&index_ask_key(connection_id)).ok().flatten().and_then(|v| v.as_bool()).unwrap_or(false)
    }

    /// The user chose the index scope (after a move, see
    /// [`Self::ai_index_must_choose`]).
    pub fn ai_index_chosen(&self, connection_id: &str) -> Result<()> {
        if self.ai_index_must_choose(connection_id) {
            self.set_setting(&index_ask_key(connection_id), &serde_json::json!(false))?;
        }
        Ok(())
    }

    /// Columns of a table (from a describe).
    pub fn meta_put_columns(&self, connection_id: &str, schema: &str, table: &str, columns: &[ColumnInfo]) -> Result<()> {
        self.meta_put_table(connection_id, schema, table, columns, None)
    }

    /// A table as described by the server: columns, and its foreign keys
    /// when the caller has them (`None` records them as not known).
    pub fn meta_put_table(&self, connection_id: &str, schema: &str, table: &str, columns: &[ColumnInfo], foreign_keys: Option<&[ForeignKey]>) -> Result<()> {
        self.meta_put_table_read_at(connection_id, schema, table, columns, foreign_keys, now_ms())
    }

    /// [`Self::meta_put_table`] for a description read from the server at
    /// `read_at` (ms; saved later, from a queue): a change DataBrain ran
    /// between the read and the save ([`Self::meta_tables_may_have_changed`])
    /// is then newer, and the saved description stale.
    pub fn meta_put_table_read_at(
        &self,
        connection_id: &str,
        schema: &str,
        table: &str,
        columns: &[ColumnInfo],
        foreign_keys: Option<&[ForeignKey]>,
        read_at: i64,
    ) -> Result<()> {
        let fks = foreign_keys.map(|f| serde_json::to_string(f).unwrap_or_else(|_| "[]".into()));
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO meta_columns (connection_id, schema_name, table_name, columns_json, seen_at, fks_json, described) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT (connection_id, schema_name, table_name) DO UPDATE SET columns_json = excluded.columns_json, seen_at = excluded.seen_at, \
             fks_json = excluded.fks_json, stale = 0, described = excluded.described",
            params![connection_id, schema, table, serde_json::to_string(columns).unwrap_or_else(|_| "[]".into()), read_at, fks, foreign_keys.is_some()],
        )?;
        // The AI's search row of the table, when it may use it.
        Self::kept_described_tx(&tx, connection_id, schema, table)?;
        Self::ai_refresh_table_tx(&tx, connection_id, schema, table)?;
        tx.commit()?;
        Ok(())
    }

    /// Every table of a schema as read from the server (the ER diagram), in
    /// one transaction. `keys_read`: the read covered foreign keys, so a
    /// table's list replaces the cached one, an empty one too (a key
    /// dropped on the server goes). Otherwise an empty list keeps the keys
    /// cached before: that read leaves them out.
    pub fn meta_put_schema_tables(&self, connection_id: &str, schema: &str, tables: &[TableColumns], keys_read: bool) -> Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let now = now_ms();
        for t in tables {
            let fks = (keys_read || !t.foreign_keys.is_empty()).then(|| serde_json::to_string(&t.foreign_keys).unwrap_or_else(|_| "[]".into()));
            tx.execute(
                "INSERT INTO meta_columns (connection_id, schema_name, table_name, columns_json, seen_at, fks_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT (connection_id, schema_name, table_name) DO UPDATE SET columns_json = excluded.columns_json, seen_at = excluded.seen_at, \
                 fks_json = coalesce(excluded.fks_json, meta_columns.fks_json), stale = 0, described = 0",
                params![connection_id, schema, t.table, serde_json::to_string(&t.columns).unwrap_or_else(|_| "[]".into()), now, fks],
            )?;
            Self::kept_described_tx(&tx, connection_id, schema, &t.table)?;
            Self::ai_refresh_table_tx(&tx, connection_id, schema, &t.table)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Every table of `schema` whose columns are cached, by name, with its
    /// foreign keys when known (the ER diagram offline), and whether any
    /// of them may be out of date.
    pub fn meta_schema_tables(&self, connection_id: &str, schema: &str) -> Result<(Vec<TableColumns>, bool)> {
        let c = self.conn.lock();
        let mut st = c.prepare_cached(&format!(
            "SELECT m.table_name, m.columns_json, m.fks_json, {STALE_SQL} FROM meta_columns m \
             WHERE m.connection_id = ?1 AND m.schema_name = ?2 ORDER BY m.table_name"
        ))?;
        let mut stale = false;
        let rows = st
            .query_map(params![connection_id, schema, 0, now_ms() - UNLISTED_COLUMNS_TTL_MS], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, bool>(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let tables = rows
            .into_iter()
            .map(|(table, cols, fks, s)| {
                stale |= s;
                TableColumns {
                    table,
                    columns: serde_json::from_str(&cols).unwrap_or_default(),
                    foreign_keys: fks.as_deref().and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default(),
                }
            })
            .filter(|t| !t.columns.is_empty())
            .collect();
        Ok((tables, stale))
    }

    /// A table as DataBrain knows it without asking the server (exact schema
    /// id, any-case name): its cached describe, from the explorer, a grid
    /// edit, lineage or an index run. `stale` when its schema changed since
    /// (or it is in a schema never listed and older than a day).
    pub fn meta_table(&self, connection_id: &str, schema: &str, name: &str) -> Result<Option<CachedTable>> {
        type Seen = (String, Option<String>, bool, Option<String>);
        let c = self.conn.lock();
        let seen: Option<Seen> = c
            .query_row(
                &format!(
                    "SELECT m.columns_json, m.fks_json, {STALE_SQL}, \
                       (SELECT o.kind FROM meta_objects o WHERE o.connection_id = m.connection_id AND o.schema_name = m.schema_name \
                          AND o.name = m.table_name ORDER BY o.kind = 'table' DESC LIMIT 1) \
                     FROM meta_columns m WHERE m.connection_id = ?1 AND m.schema_name = ?2 AND lower(m.table_name) = lower(?3)"
                ),
                params![connection_id, schema, name, now_ms() - UNLISTED_COLUMNS_TTL_MS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        Ok(seen.map(|(c, f, stale, kind)| CachedTable {
            kind,
            columns: serde_json::from_str(&c).unwrap_or_default(),
            foreign_keys: f.as_deref().and_then(|j| serde_json::from_str(j).ok()),
            stale,
        }))
    }

    /// Whether a table's cached columns may be out of date (or missing):
    /// read it again before relying on them.
    pub fn meta_table_is_stale(&self, connection_id: &str, schema: &str, name: &str) -> Result<bool> {
        Ok(self.meta_table(connection_id, schema, name)?.is_none_or(|t| t.stale))
    }

    /// Cached foreign keys that reference `table` (any schema), as (schema,
    /// table, key): "rows referencing this". `None` when no table of the
    /// connection has known foreign keys, so the cache can't tell.
    pub fn meta_foreign_keys_to(&self, connection_id: &str, table: &str) -> Result<Option<Vec<(String, String, ForeignKey)>>> {
        let c = self.conn.lock();
        let any: bool =
            c.query_row("SELECT count(*) > 0 FROM meta_columns WHERE connection_id = ?1 AND fks_json IS NOT NULL", [connection_id], |r| r.get(0))?;
        if !any {
            return Ok(None);
        }
        let mut st = c.prepare_cached("SELECT schema_name, table_name, fks_json FROM meta_columns WHERE connection_id = ?1 AND fks_json LIKE ?2")?;
        let like = format!("%{}%", table.replace('%', "").replace('_', "%"));
        let mut out = Vec::new();
        for row in st.query_map(params![connection_id, like], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
            let (schema, name, json) = row?;
            for fk in serde_json::from_str::<Vec<ForeignKey>>(&json).unwrap_or_default() {
                if fk.ref_table.eq_ignore_ascii_case(table) {
                    out.push((schema.clone(), name.clone(), fk));
                }
            }
        }
        Ok(Some(out))
    }

    /// Cached columns of a table (exact schema and name).
    pub fn meta_columns(&self, connection_id: &str, schema: &str, table: &str) -> Result<Option<CachedColumns>> {
        let c = self.conn.lock();
        let row: Option<(String, bool)> = c
            .query_row(
                &format!("SELECT m.columns_json, {STALE_SQL} FROM meta_columns m WHERE m.connection_id = ?1 AND m.schema_name = ?2 AND m.table_name = ?3"),
                params![connection_id, schema, table, now_ms() - UNLISTED_COLUMNS_TTL_MS],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(j, stale)| CachedColumns { columns: serde_json::from_str(&j).unwrap_or_default(), stale }))
    }

    /// A table's whole description as last read from the server (columns,
    /// foreign keys, and its object row's comment and row estimate), when
    /// the cache holds one that is still current (see [`STALE_SQL`]): the
    /// table tab opens from it. `None` when it was never described, may be out of date, or came
    /// from a schema-wide read (which may lack defaults or keys). Exact
    /// schema and table names.
    pub fn meta_described(&self, connection_id: &str, schema: &str, table: &str) -> Result<Option<DescribedTable>> {
        let row: Option<(String, Option<String>, bool)> = {
            let c = self.conn.lock();
            c.query_row(
                &format!(
                    "SELECT m.columns_json, m.fks_json, {STALE_SQL} FROM meta_columns m \
                     WHERE m.connection_id = ?1 AND m.schema_name = ?2 AND m.table_name = ?3 AND m.described = 1"
                ),
                params![connection_id, schema, table, now_ms() - UNLISTED_COLUMNS_TTL_MS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        };
        let Some((columns, Some(fks), false)) = row else { return Ok(None) };
        let (Ok(columns), Ok(fks)) = (serde_json::from_str::<Vec<ColumnInfo>>(&columns), serde_json::from_str::<Vec<ForeignKey>>(&fks)) else {
            return Ok(None);
        };
        if columns.is_empty() {
            return Ok(None);
        }
        let Some(object) = self.meta_object(connection_id, schema, table)?.filter(|o| o.name == table && o.schema == schema && o.kind.is_relation()) else {
            return Ok(None);
        };
        Ok(Some(DescribedTable { object, columns, foreign_keys: fks }))
    }

    /// Something run at `at` (ms) may have changed these connections'
    /// tables (DDL run from DataBrain, a COMMIT): their cached columns read
    /// no later than that count as stale, so the next look reads them
    /// again. One row a connection, whatever its cache holds.
    pub fn meta_tables_may_have_changed(&self, connection_ids: &[String], at: i64) -> Result<()> {
        let c = self.conn.lock();
        let mut st = c.prepare_cached(
            "INSERT INTO meta_tables_changed (connection_id, changed_at) VALUES (?1, ?2) \
             ON CONFLICT (connection_id) DO UPDATE SET changed_at = max(changed_at, excluded.changed_at)",
        )?;
        for id in connection_ids {
            st.execute(params![id, at])?;
        }
        Ok(())
    }

    /// Something run may have written on these connections' databases (DML,
    /// DDL, a load, saved grid edits, anything not a read): their write
    /// count moves on, so rows read from them before now aren't reused.
    pub fn mark_written(&self, connection_ids: &[String]) -> Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        bump_writes(&tx, connection_ids)?;
        tx.commit()?;
        Ok(())
    }

    /// A write starts on these connections' databases at `at` (ms): their
    /// count moves on, and until [`Self::end_write`] a read from them is
    /// never reused (it may see part of the write, as a load committing
    /// batch by batch). Returns the write's rows, for `end_write`. Rows
    /// older than [`OPEN_WRITE_TTL_MS`] (a process that ended in a write)
    /// are dropped.
    pub fn begin_write(&self, connection_ids: &[String], at: i64) -> Result<Vec<i64>> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM conn_writes_open WHERE since < ?1", params![at - OPEN_WRITE_TTL_MS])?;
        bump_writes(&tx, connection_ids)?;
        let mut open = Vec::with_capacity(connection_ids.len());
        {
            let mut st = tx.prepare_cached("INSERT INTO conn_writes_open (connection_id, since) VALUES (?1, ?2)")?;
            for id in connection_ids {
                st.execute(params![id, at])?;
                open.push(tx.last_insert_rowid());
            }
        }
        tx.commit()?;
        Ok(open)
    }

    /// The write of [`Self::begin_write`] (its rows `open`) still goes on
    /// at `at`: it counts for another [`OPEN_WRITE_TTL_MS`].
    pub fn renew_write(&self, open: &[i64], at: i64) -> Result<()> {
        let c = self.conn.lock();
        let mut st = c.prepare_cached("UPDATE conn_writes_open SET since = ?2 WHERE id = ?1")?;
        for id in open {
            st.execute(params![id, at])?;
        }
        Ok(())
    }

    /// The write of [`Self::begin_write`] is done (however it ended): the
    /// count moves on again (a read during it counts as before it).
    pub fn end_write(&self, connection_ids: &[String], open: &[i64]) -> Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        bump_writes(&tx, connection_ids)?;
        {
            let mut st = tx.prepare_cached("DELETE FROM conn_writes_open WHERE id = ?1")?;
            for id in open {
                st.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The connection's write count (0: nothing DataBrain ran wrote there)
    /// and whether a write is going on there now (`now`, ms; this process
    /// or another one on the workspace).
    pub fn write_state(&self, connection_id: &str, now: i64) -> Result<(i64, bool)> {
        let c = self.conn.lock();
        let seq = c.query_row("SELECT seq FROM conn_writes WHERE connection_id = ?1", params![connection_id], |r| r.get(0)).optional()?.unwrap_or(0);
        let writing: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM conn_writes_open WHERE connection_id = ?1 AND since >= ?2)",
            params![connection_id, now - OPEN_WRITE_TTL_MS],
            |r| r.get(0),
        )?;
        Ok((seq, writing))
    }

    /// The table's object row as a describe gave it (its comment and row
    /// estimate, which some listings lack, e.g. BigQuery's): what it
    /// doesn't say keeps what the listing said.
    pub fn meta_put_described_object(&self, connection_id: &str, object: &DbObject) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO meta_objects (connection_id, schema_name, name, kind, comment, row_estimate, seen_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT (connection_id, schema_name, kind, name) DO UPDATE SET comment = coalesce(excluded.comment, comment), \
             row_estimate = coalesce(excluded.row_estimate, row_estimate)",
            params![connection_id, object.schema, object.name, kind_str(object.kind), object.comment, object.row_estimate, now_ms()],
        )?;
        Ok(())
    }

    /// Cached column names of a table (exact schema id, any-case name).
    pub fn meta_column_names(&self, connection_id: &str, schema: &str, table: &str) -> Result<Option<Vec<String>>> {
        let c = self.conn.lock();
        let json: Option<String> = c
            .query_row(
                "SELECT columns_json FROM meta_columns WHERE connection_id = ?1 AND schema_name = ?2 AND lower(table_name) = lower(?3)",
                params![connection_id, schema, table],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.map(|j| serde_json::from_str::<Vec<ColumnInfo>>(&j).unwrap_or_default().into_iter().map(|c| c.name).collect()))
    }

    /// A table/view seen while browsing (explorer, ⌘P, completion), by
    /// `schema.name` or bare `name` (case-insensitive; the schema may be the
    /// last part of a `catalog.schema` id). Returns (schema, name).
    pub fn meta_get(&self, connection_id: &str, reference: &str) -> Result<Option<(String, String)>> {
        // The last name is the table (a quoted one may contain dots).
        let (schema, name) = crate::paths::split_reference(reference);
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT schema_name, name FROM meta_objects \
                 WHERE connection_id = ?1 AND lower(name) = lower(?2) AND kind NOT IN ('function', 'procedure', 'package', 'sequence', 'other') \
                   AND (?3 IS NULL OR lower(schema_name) = lower(?3) OR substr(lower(schema_name), -length(?3) - 1) = '.' || lower(?3)) \
                 ORDER BY length(schema_name) LIMIT 1",
                params![connection_id, name, schema],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Every cached table/view `reference` may mean (as [`Self::meta_get`]
    /// reads it), shortest schema first: a bare name can be in several
    /// schemas, and the caller picks one it may use.
    pub fn meta_find_named(&self, connection_id: &str, reference: &str) -> Result<Vec<(String, String)>> {
        // The last name is the table (a quoted one may contain dots).
        let (schema, name) = crate::paths::split_reference(reference);
        let c = self.conn.lock();
        let mut st = c.prepare_cached(
            "SELECT DISTINCT schema_name, name FROM meta_objects \
             WHERE connection_id = ?1 AND lower(name) = lower(?2) AND kind NOT IN ('function', 'procedure', 'package', 'sequence', 'other') \
               AND (?3 IS NULL OR lower(schema_name) = lower(?3) OR substr(lower(schema_name), -length(?3) - 1) = '.' || lower(?3)) \
             ORDER BY length(schema_name), schema_name",
        )?;
        let rows = st.query_map(params![connection_id, name, schema], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// A cached object of `schema` named `name` (any case): tables and views
    /// before routines, the exact-case name first, a table before a view.
    pub fn meta_object(&self, connection_id: &str, schema: &str, name: &str) -> Result<Option<DbObject>> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT schema_name, name, kind, comment, row_estimate FROM meta_objects \
                 WHERE connection_id = ?1 AND lower(schema_name) = lower(?2) AND lower(name) = lower(?3) \
                 ORDER BY kind IN ('function', 'procedure', 'package', 'sequence', 'other'), name <> ?3, kind <> 'table' LIMIT 1",
                params![connection_id, schema, name],
                |r| Ok(DbObject { schema: r.get(0)?, name: r.get(1)?, kind: parse_kind(&r.get::<_, String>(2)?), comment: r.get(3)?, row_estimate: r.get(4)? }),
            )
            .optional()?)
    }

    /// `[catalog.]schema.table[.column]` or `table[.column]` from the cache.
    /// `Ok(None)` when the table, or a column that was asked for, is not
    /// cached (columns are cached only for tables that were opened).
    pub fn meta_resolve_path(&self, connection_id: &str, path: &str) -> Result<Option<String>> {
        use crate::paths::{path_parts, path_text, table_path};
        if let Some((s, n)) = self.meta_get(connection_id, path)? {
            return Ok(Some(table_path(&s, &n, None)));
        }
        let mut parts = path_parts(path);
        let Some(col) = parts.pop().filter(|_| !parts.is_empty()) else { return Ok(None) };
        let Some((s, n)) = self.meta_get(connection_id, &path_text(&parts))? else { return Ok(None) };
        let cols = self.meta_column_names(connection_id, &s, &n)?.unwrap_or_default();
        Ok(cols.into_iter().find(|c| c.eq_ignore_ascii_case(&col)).map(|c| table_path(&s, &n, Some(&c))))
    }

    /// Cached functions/procedures/packages whose name contains `query`, in
    /// `schema` when given; prefix matches and short names first.
    pub fn meta_complete_routines(&self, connection_id: &str, schema: Option<&str>, query: &str, limit: usize) -> Result<Vec<DbObject>> {
        let q = query.trim().to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let c = self.conn.lock();
        let mut st = c.prepare_cached(
            "SELECT schema_name, name, kind, comment FROM meta_objects \
             WHERE connection_id = ?1 AND kind IN ('function', 'procedure', 'package') AND (?2 IS NULL OR lower(schema_name) = lower(?2)) \
               AND lower(name) LIKE '%' || ?3 || '%' ESCAPE '\\' \
             ORDER BY lower(name) NOT LIKE ?3 || '%' ESCAPE '\\', length(name), name LIMIT ?4",
        )?;
        let rows = st
            .query_map(params![connection_id, schema, q, limit as i64], |r| {
                let kind: String = r.get(2)?;
                Ok(DbObject {
                    schema: r.get(0)?,
                    name: r.get(1)?,
                    kind: serde_json::from_value(serde_json::Value::String(kind)).unwrap_or(ObjectKind::Function),
                    comment: r.get(3)?,
                    row_estimate: None,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Number of cached objects of a connection.
    pub fn meta_count(&self, connection_id: &str) -> Result<i64> {
        Ok(self.conn.lock().query_row("SELECT count(*) FROM meta_objects WHERE connection_id = ?1", [connection_id], |r| r.get(0))?)
    }

    /// Whether `schema.name` is a view (or materialized view) as the cache lists it.
    pub fn meta_is_view(&self, connection_id: &str, schema: &str, name: &str) -> Result<bool> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT 1 FROM meta_objects WHERE connection_id = ?1 AND schema_name = ?2 AND name = ?3 AND kind IN ('view', 'materialized_view') LIMIT 1",
                params![connection_id, schema, name],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Keep a view's definition (its DDL as the database gives it), with the
    /// view's current version.
    pub fn meta_view_sql_put(&self, connection_id: &str, schema: &str, name: &str, sql: &str) -> Result<()> {
        let c = self.conn.lock();
        let version: Option<String> = c
            .query_row(
                "SELECT version FROM meta_objects WHERE connection_id = ?1 AND schema_name = ?2 AND name = ?3 AND kind IN ('view', 'materialized_view') LIMIT 1",
                params![connection_id, schema, name],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        c.execute(
            "INSERT INTO meta_views (connection_id, schema_name, name, sql, version, seen_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT (connection_id, schema_name, name) DO UPDATE SET sql = excluded.sql, version = excluded.version, seen_at = excluded.seen_at",
            params![connection_id, schema, name, sql, version, now_ms()],
        )?;
        Ok(())
    }

    /// Whether a view's kept definition is tied to a version the database
    /// gives (so a change is seen); false: none kept, or the database gives
    /// no versions (read it again before trusting it).
    pub fn meta_view_sql_versioned(&self, connection_id: &str, schema: &str, name: &str) -> Result<bool> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT 1 FROM meta_views WHERE connection_id = ?1 AND schema_name = ?2 AND name = ?3 AND version IS NOT NULL",
                params![connection_id, schema, name],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// A view's kept definition, while it is current: the view is still
    /// listed, as a view, at the version it was read at (where the database
    /// gives versions). `None`: not known.
    pub fn meta_view_sql(&self, connection_id: &str, schema: &str, name: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT v.sql FROM meta_views v JOIN meta_objects o ON o.connection_id = v.connection_id AND o.schema_name = v.schema_name \
                   AND o.name = v.name AND o.kind IN ('view', 'materialized_view') \
                 WHERE v.connection_id = ?1 AND v.schema_name = ?2 AND v.name = ?3 AND v.version IS o.version LIMIT 1",
                params![connection_id, schema, name],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn meta_clear(&self, connection_id: &str) -> Result<()> {
        // One transaction: all of it goes, or none (an error halfway left
        // the AI's tables pointing at a cache that was gone).
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        Self::meta_clear_tx(&tx, connection_id, true)?;
        tx.commit()?;
        Ok(())
    }

    /// `keep`: the user cleared the cache of a server that is still the
    /// same, so what the AI may use is kept until it is read again (see
    /// `keep_tx`). Not when the connection points elsewhere.
    pub(crate) fn meta_clear_tx(tx: &rusqlite::Transaction<'_>, connection_id: &str, keep: bool) -> Result<()> {
        if keep {
            Self::keep_tx(tx, connection_id, None)?;
        } else {
            Self::kept_forget_tx(tx, connection_id)?;
        }
        tx.execute("DELETE FROM meta_objects WHERE connection_id = ?1", [connection_id])?;
        tx.execute("DELETE FROM meta_columns WHERE connection_id = ?1", [connection_id])?;
        tx.execute("DELETE FROM meta_views WHERE connection_id = ?1", [connection_id])?;
        tx.execute("DELETE FROM meta_schemas WHERE connection_id = ?1", [connection_id])?;
        tx.execute("DELETE FROM meta_catalogs WHERE connection_id = ?1", [connection_id])?;
        Self::index_unread_tx(tx, connection_id, None)?;
        tx.execute("UPDATE meta_conn_state SET catalogs_at = NULL, schemas_at = NULL, checked_at = NULL WHERE connection_id = ?1", [connection_id])?;
        // The tables the AI could use are gone with them, but those kept
        // (its scope stays).
        Self::ai_refresh_tx(tx, connection_id, None)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(schema: &str, name: &str, kind: ObjectKind) -> DbObject {
        DbObject { schema: schema.into(), name: name.into(), kind, comment: None, row_estimate: None }
    }

    /// A view's kept definition is given while it is current: still listed
    /// as a view at the version it was read at; never for a table, a
    /// changed or dropped view, or after the cache is cleared.
    #[test]
    fn view_definitions_are_kept_while_current() {
        let ws = Workspace::open_in_memory().unwrap();
        let v = |x: &str| [("view:v".to_string(), x.to_string())].into_iter().collect::<HashMap<_, _>>();
        ws.meta_put_listing("c", "s", &[o("s", "v", ObjectKind::View), o("s", "t", ObjectKind::Table)], Some(&v("1")), None).unwrap();
        assert!(ws.meta_is_view("c", "s", "v").unwrap() && !ws.meta_is_view("c", "s", "t").unwrap());
        assert_eq!(ws.meta_view_sql("c", "s", "v").unwrap(), None, "not read yet");
        ws.meta_view_sql_put("c", "s", "v", "create view s.v as select a from s.t").unwrap();
        assert_eq!(ws.meta_view_sql("c", "s", "v").unwrap().as_deref(), Some("create view s.v as select a from s.t"));
        ws.meta_view_sql_put("c", "s", "t", "not a view").unwrap();
        assert_eq!(ws.meta_view_sql("c", "s", "t").unwrap(), None, "a table has none");
        // Changed since (another version): not given.
        ws.meta_put_listing("c", "s", &[o("s", "v", ObjectKind::View)], Some(&v("2")), None).unwrap();
        assert_eq!(ws.meta_view_sql("c", "s", "v").unwrap(), None);
        // Read again, then dropped, then the cache cleared.
        ws.meta_view_sql_put("c", "s", "v", "create view s.v as select b from s.t").unwrap();
        assert!(ws.meta_view_sql("c", "s", "v").unwrap().is_some());
        ws.meta_put_listing("c", "s", &[], Some(&HashMap::new()), None).unwrap();
        assert_eq!(ws.meta_view_sql("c", "s", "v").unwrap(), None, "dropped");
        ws.meta_put_listing("c", "s", &[o("s", "v", ObjectKind::View)], Some(&v("2")), None).unwrap();
        assert!(ws.meta_view_sql("c", "s", "v").unwrap().is_some(), "listed again at the version it was read at");
        ws.meta_clear("c").unwrap();
        assert_eq!(ws.meta_view_sql("c", "s", "v").unwrap(), None);
    }

    /// A table whose name contains a dot is found by its quoted path, and
    /// paths come back quoted (a note target reads back the same table).
    #[test]
    fn dotted_table_names_resolve_when_quoted() {
        let ws = Workspace::open_in_memory().unwrap();
        ws.meta_put_schema("c", "sales", &[o("sales", "orders.2024", ObjectKind::Table), o("sales", "orders", ObjectKind::Table)]).unwrap();
        let cols = vec![ColumnInfo { name: "amount".into(), data_type: "int".into(), nullable: true, is_primary_key: false, default: None, comment: None }];
        ws.meta_put_columns("c", "sales", "orders.2024", &cols).unwrap();
        assert_eq!(ws.meta_get("c", r#"sales."orders.2024""#).unwrap(), Some(("sales".into(), "orders.2024".into())));
        assert_eq!(ws.meta_get("c", r#""orders.2024""#).unwrap(), Some(("sales".into(), "orders.2024".into())), "bare, quoted");
        assert_eq!(ws.meta_resolve_path("c", r#"sales."orders.2024""#).unwrap().as_deref(), Some(r#"sales."orders.2024""#));
        assert_eq!(ws.meta_resolve_path("c", r#"sales."orders.2024".AMOUNT"#).unwrap().as_deref(), Some(r#"sales."orders.2024".amount"#));
        // Unquoted, the dots are levels: table `2024` of schema `sales.orders`.
        assert_eq!(ws.meta_get("c", "sales.orders.2024").unwrap(), None);
        assert_eq!(ws.meta_find_named("c", r#"sales."orders.2024""#).unwrap(), vec![("sales".to_string(), "orders.2024".to_string())]);
        // Plain names as before.
        assert_eq!(ws.meta_resolve_path("c", "sales.orders").unwrap().as_deref(), Some("sales.orders"));
    }

    /// The ER diagram's tables: saved from a live read, read back offline;
    /// an empty key list keeps the keys known before.
    #[test]
    fn schema_tables_round_trip_and_keep_known_keys() {
        let ws = Workspace::open_in_memory().unwrap();
        let col = |n: &str| ColumnInfo { name: n.into(), data_type: "int".into(), nullable: false, is_primary_key: n == "id", default: None, comment: None };
        let fk = ForeignKey { columns: vec!["customer_id".into()], ref_schema: "s".into(), ref_table: "customers".into(), ref_columns: vec!["id".into()] };
        let t = |name: &str, cols: &[&str], fks: Vec<ForeignKey>| TableColumns {
            table: name.into(),
            columns: cols.iter().map(|c| col(c)).collect(),
            foreign_keys: fks,
        };
        assert_eq!(ws.meta_schema_tables("c", "s").unwrap(), (vec![], false), "nothing cached");
        ws.meta_put_schema_tables("c", "s", &[t("orders", &["id", "customer_id"], vec![fk.clone()]), t("customers", &["id"], vec![])], true).unwrap();
        let (tables, _) = ws.meta_schema_tables("c", "s").unwrap();
        assert_eq!(tables, vec![t("customers", &["id"], vec![]), t("orders", &["id", "customer_id"], vec![fk.clone()])]);
        assert!(ws.meta_schema_tables("c", "other").unwrap().0.is_empty() && ws.meta_schema_tables("d", "s").unwrap().0.is_empty());
        // A later read that leaves keys out (Snowflake, Databricks) keeps them; new columns replace the old.
        ws.meta_put_schema_tables("c", "s", &[t("orders", &["id", "customer_id", "total"], vec![])], false).unwrap();
        let (tables, _) = ws.meta_schema_tables("c", "s").unwrap();
        assert_eq!(tables[1], t("orders", &["id", "customer_id", "total"], vec![fk.clone()]));
        // One that reads keys and finds none: the key was dropped on the server.
        ws.meta_put_schema_tables("c", "s", &[t("orders", &["id", "customer_id", "total"], vec![])], true).unwrap();
        let (tables, _) = ws.meta_schema_tables("c", "s").unwrap();
        assert_eq!(tables[1], t("orders", &["id", "customer_id", "total"], vec![]), "dropped key gone");
        // What a describe cached is there too.
        ws.meta_put_columns("c", "s", "items", &[col("id")]).unwrap();
        assert_eq!(ws.meta_schema_tables("c", "s").unwrap().0.iter().map(|t| t.table.as_str()).collect::<Vec<_>>(), vec!["customers", "items", "orders"]);
    }

    #[test]
    fn listings_replace_searches_add() {
        let ws = Workspace::open_in_memory().unwrap();
        ws.meta_put_schema("c", "s", &[o("s", "orders", ObjectKind::Table), o("s", "old", ObjectKind::Table), o("s", "f", ObjectKind::Function)]).unwrap();
        assert_eq!(ws.meta_count("c").unwrap(), 3, "tables and routines are cached");
        // Routines are for routine completion only, never tables.
        assert_eq!(ws.meta_complete_routines("c", None, "", 10).unwrap().iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), vec!["f"]);
        ws.meta_add_objects("c", &[o("t", "orders_archive", ObjectKind::View)]).unwrap();
        // A new listing of `s` drops tables that are gone, keeps other schemas.
        ws.meta_put_schema("c", "s", &[o("s", "orders", ObjectKind::Table)]).unwrap();
        let names: Vec<String> = ws.kn_complete("c", None, "ord", 10).unwrap().into_iter().map(|r| format!("{}.{} {}", r.0, r.1, r.2)).collect();
        assert_eq!(names, vec!["s.orders table", "t.orders_archive view"]);
        assert!(ws.kn_complete("c", None, "old", 10).unwrap().is_empty());

        let cols = vec![ColumnInfo { name: "id".into(), data_type: "int".into(), nullable: false, is_primary_key: true, default: None, comment: None }];
        ws.meta_put_columns("c", "s", "orders", &cols).unwrap();
        assert_eq!(ws.kn_column_names("c", "s", "ORDERS").unwrap().unwrap(), vec!["id"]);
        // Note targets: table, schema.table, catalog.schema ids, cached columns.
        assert_eq!(ws.meta_resolve_path("c", "ORDERS").unwrap().as_deref(), Some("s.orders"));
        assert_eq!(ws.meta_resolve_path("c", "s.orders.ID").unwrap().as_deref(), Some("s.orders.id"));
        assert!(ws.meta_resolve_path("c", "s.orders.nope").unwrap().is_none());
        assert!(ws.meta_resolve_path("c", "x.orders").unwrap().is_none());
        assert!(ws.meta_resolve_path("c", "f").unwrap().is_none(), "functions are not tables");
        ws.meta_add_objects("c", &[o("main.sales", "items", ObjectKind::Table)]).unwrap();
        assert_eq!(ws.meta_resolve_path("c", "sales.items").unwrap().as_deref(), Some("main.sales.items"));
        ws.delete_connection_cache_for_test("c");
        assert_eq!(ws.meta_count("c").unwrap(), 0);
        assert!(ws.kn_column_names("c", "s", "orders").unwrap().is_none());
    }

    fn sch(name: &str, cat: Option<&str>) -> SchemaInfo {
        SchemaInfo { name: name.into(), is_default: false, catalog: cat.map(str::to_string) }
    }

    fn cols(names: &[&str]) -> Vec<ColumnInfo> {
        names
            .iter()
            .map(|n| ColumnInfo { name: (*n).into(), data_type: "int".into(), nullable: true, is_primary_key: false, default: None, comment: None })
            .collect()
    }

    #[test]
    fn catalogs_and_schemas_lists() {
        let ws = Workspace::open_in_memory().unwrap();
        assert!(ws.meta_catalogs("c").unwrap().is_none(), "never listed");
        ws.meta_put_catalogs("c", &[CatalogInfo { name: "main".into(), is_default: true }, CatalogInfo { name: "dev".into(), is_default: false }]).unwrap();
        assert_eq!(ws.meta_catalogs("c").unwrap().unwrap().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["main", "dev"]);
        assert!(ws.meta_schemas("c", Some("dev")).unwrap().is_none());
        ws.meta_put_schemas("c", Some("dev"), &[sch("dev.a", Some("dev")), sch("dev.b", Some("dev"))]).unwrap();
        assert_eq!(ws.meta_schemas("c", Some("dev")).unwrap().unwrap().len(), 2);
        assert!(ws.meta_schemas("c", None).unwrap().is_none(), "the full list was never read");
        ws.meta_put_listing("c", "dev.a", &[o("dev.a", "t", ObjectKind::Table)], None, None).unwrap();
        // A schema of `dev` is gone: its listing goes too, the other stays.
        ws.meta_put_schemas("c", Some("dev"), &[sch("dev.b", Some("dev"))]).unwrap();
        assert!(ws.meta_listing("c", "dev.a").unwrap().is_none());
        ws.meta_put_listing("c", "dev.b", &[o("dev.b", "t", ObjectKind::Table)], None, None).unwrap();
        // Catalog `dev` dropped: its schemas and listings go.
        ws.meta_put_catalogs("c", &[CatalogInfo { name: "main".into(), is_default: true }]).unwrap();
        assert!(ws.meta_listing("c", "dev.b").unwrap().is_none());
        assert!(ws.meta_schemas("c", Some("dev")).unwrap().is_none());
        // A full list makes every catalog's list complete.
        ws.meta_put_schemas("c", None, &[sch("main.x", Some("main")), sch("main.y", Some("main"))]).unwrap();
        assert_eq!(ws.meta_schemas("c", Some("main")).unwrap().unwrap().len(), 2);
        assert_eq!(ws.meta_schemas("c", None).unwrap().unwrap().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["main.x", "main.y"]);
        // Searching adds objects in an unlisted schema, which is not a listing.
        ws.meta_add_objects("c", &[o("main.z", "hit", ObjectKind::Table)]).unwrap();
        assert!(ws.meta_listing("c", "main.z").unwrap().is_none());
    }

    #[test]
    fn versions_drive_stale_columns_and_incremental_changes() {
        let ws = Workspace::open_in_memory().unwrap();
        let v = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>();
        let objs = [o("s", "a", ObjectKind::Table), o("s", "b", ObjectKind::Table), o("s", "a", ObjectKind::Function), o("s", "q", ObjectKind::Sequence)];
        ws.meta_put_listing("c", "s", &objs, Some(&v(&[("table:a", "1"), ("table:b", "1"), ("function:a", "1"), ("sequence:q", "1")])), Some("fp1")).unwrap();
        let l = ws.meta_listing("c", "s").unwrap().unwrap();
        assert_eq!(l.objects.len(), 4, "a table and a function may share a name; sequences are kept");
        assert_eq!(ws.meta_listed_schemas("c").unwrap(), vec![("s".to_string(), Some("fp1".to_string()))]);
        ws.meta_put_columns("c", "s", "a", &cols(&["id"])).unwrap();
        ws.meta_put_columns("c", "s", "b", &cols(&["id"])).unwrap();
        assert!(!ws.meta_columns("c", "s", "a").unwrap().unwrap().stale);

        // `b` changed, `a` dropped as a table, `n` new: only those are fetched.
        ws.meta_apply_changes(
            "c",
            "s",
            &[o("s", "b", ObjectKind::Table), o("s", "n", ObjectKind::View)],
            &["table:a".into()],
            &v(&[("table:b", "2"), ("view:n", "1"), ("function:a", "1"), ("sequence:q", "1")]),
            Some("fp2"),
        )
        .unwrap();
        let names: Vec<String> = ws.meta_listing("c", "s").unwrap().unwrap().objects.iter().map(|o| version_key(o.kind, &o.name)).collect();
        assert_eq!(names, vec!["function:a", "table:b", "view:n", "sequence:q"]);
        assert!(ws.meta_columns("c", "s", "b").unwrap().unwrap().stale, "changed table: columns stale but kept");
        assert_eq!(ws.meta_column_names("c", "s", "b").unwrap().unwrap(), vec!["id"], "still usable offline");
        assert!(ws.meta_columns("c", "s", "a").unwrap().is_some(), "function `a` keeps the name present");
        assert_eq!(ws.meta_versions("c", "s").unwrap()["table:b"], "2");
        ws.meta_put_columns("c", "s", "b", &cols(&["id", "x"])).unwrap();
        assert!(!ws.meta_columns("c", "s", "b").unwrap().unwrap().stale, "describe refreshes");

        // A full listing with versions: only changed objects go stale; gone ones lose columns.
        ws.meta_put_columns("c", "s", "n", &cols(&["v"])).unwrap();
        ws.meta_put_listing(
            "c",
            "s",
            &[o("s", "b", ObjectKind::Table), o("s", "n", ObjectKind::View)],
            Some(&v(&[("table:b", "2"), ("view:n", "9")])),
            Some("fp3"),
        )
        .unwrap();
        assert!(!ws.meta_columns("c", "s", "b").unwrap().unwrap().stale);
        assert!(ws.meta_columns("c", "s", "n").unwrap().unwrap().stale);
        assert!(ws.meta_columns("c", "s", "a").unwrap().is_none(), "no object `a` any more");
        // Without versions, a listing at an unknown fingerprint makes all columns stale.
        ws.meta_put_columns("c", "s", "b", &cols(&["id"])).unwrap();
        ws.meta_put_schema("c", "s", &[o("s", "b", ObjectKind::Table)]).unwrap();
        assert!(ws.meta_columns("c", "s", "b").unwrap().unwrap().stale);
        assert!(ws.meta_versions("c", "s").unwrap().is_empty());
        // Completion only offers relations.
        ws.meta_put_schema("c", "s", &[o("s", "b", ObjectKind::Table), o("s", "q", ObjectKind::Sequence)]).unwrap();
        assert_eq!(ws.kn_complete("c", None, "", 10).unwrap().len(), 1);
    }

    #[test]
    fn a_table_is_known_from_its_latest_read() {
        let ws = Workspace::open_in_memory().unwrap();
        let col = |n: &str| ColumnInfo { name: n.into(), data_type: "int".into(), nullable: true, is_primary_key: false, default: None, comment: None };
        let fk = ForeignKey { columns: vec!["cust".into()], ref_schema: "s".into(), ref_table: "customers".into(), ref_columns: vec!["id".into()] };
        assert!(ws.meta_table("c", "s", "orders").unwrap().is_none());

        // The explorer described it, foreign keys included.
        ws.meta_put_table("c", "s", "orders", &[col("id"), col("cust")], Some(std::slice::from_ref(&fk))).unwrap();
        let t = ws.meta_table("c", "s", "ORDERS").unwrap().unwrap();
        assert_eq!((t.columns.len(), t.foreign_keys.clone(), t.stale), (2, Some(vec![fk.clone()]), false));
        // Columns cached without them: not known (not "none").
        ws.meta_put_columns("c", "s", "orders", &[col("id"), col("cust")]).unwrap();
        assert_eq!(ws.meta_table("c", "s", "orders").unwrap().unwrap().foreign_keys, None);

        // An index run writes the same store: its read is the latest.
        let indexed = crate::KnObject {
            schema: "s".into(),
            name: "orders".into(),
            kind: "table".into(),
            comment: None,
            row_estimate: None,
            columns: vec![col("id"), col("cust"), col("added")],
            foreign_keys: vec![fk.clone()],
        };
        ws.kn_upsert_objects("c", &[indexed]).unwrap();
        let t = ws.meta_table("c", "s", "orders").unwrap().unwrap();
        assert_eq!((t.kind.as_deref(), t.columns.len(), t.foreign_keys), (Some("table"), 3, Some(vec![fk])));
        assert_eq!(ws.kn_column_names("c", "s", "orders").unwrap().unwrap(), vec!["id", "cust", "added"]);
        // A describe after it wins again.
        ws.meta_put_columns("c", "s", "orders", &[col("id")]).unwrap();
        assert_eq!(ws.kn_column_names("c", "s", "orders").unwrap().unwrap(), vec!["id"]);

        // The schema changed since: still shown, marked stale.
        ws.conn.lock().execute("UPDATE meta_columns SET stale = 1", []).unwrap();
        assert!(ws.meta_table("c", "s", "orders").unwrap().unwrap().stale);
        // "Rows referencing this" reads the same store.
        ws.meta_put_table(
            "c",
            "s",
            "items",
            &[col("cust")],
            Some(&[ForeignKey { columns: vec!["cust".into()], ref_schema: "s".into(), ref_table: "orders".into(), ref_columns: vec!["id".into()] }]),
        )
        .unwrap();
        assert_eq!(ws.meta_foreign_keys_to("c", "orders").unwrap().unwrap().len(), 1);
        assert_eq!(ws.meta_foreign_keys_to("other", "orders").unwrap(), None, "nothing known: can't tell");
    }

    /// An index run skips a schema whose fingerprint it kept. When the
    /// columns it read leave the cache, the fingerprint goes with them, so
    /// the next run reads the schema again; when nothing is lost it stays.
    #[test]
    fn losing_indexed_columns_forgets_the_index_fingerprint() {
        let k = |name: &str| crate::KnObject {
            schema: "sales".into(),
            name: name.into(),
            kind: "table".into(),
            comment: None,
            row_estimate: None,
            columns: cols(&["id"]),
            foreign_keys: vec![],
        };
        let indexed = || {
            let ws = Workspace::open_in_memory().unwrap();
            ws.meta_put_schemas("c", None, &[sch("sales", None), sch("hr", None)]).unwrap();
            ws.kn_replace_schema("c", "sales", &[k("orders"), k("items")]).unwrap();
            ws.kn_set_fingerprint("c", "sales", Some("fp")).unwrap();
            ws.kn_set_fingerprint("c", "hr", Some("fp")).unwrap();
            ws
        };
        let kept = |ws: &Workspace| ws.kn_fingerprints("c").unwrap().contains_key("sales");
        let both = [o("sales", "orders", ObjectKind::Table), o("sales", "items", ObjectKind::Table)];

        // Nothing lost: the same listing, a describe, another schema's listing.
        let ws = indexed();
        ws.meta_put_schema("c", "sales", &both).unwrap();
        ws.meta_put_columns("c", "sales", "orders", &cols(&["id", "total"])).unwrap();
        ws.meta_put_schema("c", "hr", &[]).unwrap();
        ws.meta_put_schemas("c", None, &[sch("sales", None), sch("hr", None)]).unwrap();
        assert!(kept(&ws), "an unchanged schema is still skipped");
        assert!(ws.kn_fingerprints("c").unwrap().contains_key("hr"));

        // A listing without a table that had columns.
        ws.meta_put_schema("c", "sales", &both[..1]).unwrap();
        assert!(!kept(&ws), "a listing dropped items' columns");
        assert!(ws.kn_fingerprints("c").unwrap().contains_key("hr"), "other schemas keep theirs");

        // An empty listing, an incremental refresh, a schema list without it, a cleared cache.
        let ws = indexed();
        ws.meta_put_schema("c", "sales", &[]).unwrap();
        assert!(!kept(&ws), "an empty listing");
        let ws = indexed();
        ws.meta_put_schema("c", "sales", &both).unwrap();
        ws.meta_apply_changes("c", "sales", &[], &["table:items".into()], &Default::default(), None).unwrap();
        assert!(!kept(&ws), "a refresh that removes a table");
        let ws = indexed();
        ws.meta_put_schemas("c", None, &[sch("hr", None)]).unwrap();
        assert!(!kept(&ws), "the schema left the schema list");
        assert!(ws.kn_fingerprints("c").unwrap().contains_key("hr"));
        let ws = indexed();
        ws.meta_clear("c").unwrap();
        assert!(ws.kn_fingerprints("c").unwrap().is_empty(), "the cache was cleared");
    }

    #[test]
    fn columns_of_schemas_never_listed_go_stale_after_a_day() {
        let ws = Workspace::open_in_memory().unwrap();
        let col = ColumnInfo { name: "id".into(), data_type: "int".into(), nullable: true, is_primary_key: false, default: None, comment: None };
        // `s` listed in full (refreshes check it); `t` only seen by completion.
        ws.meta_put_schemas("c", None, &[sch("s", None), sch("t", None)]).unwrap();
        ws.meta_put_schema("c", "s", &[o("s", "a", ObjectKind::Table)]).unwrap();
        ws.meta_put_columns("c", "s", "a", std::slice::from_ref(&col)).unwrap();
        ws.meta_put_columns("c", "t", "b", std::slice::from_ref(&col)).unwrap();
        let stale = |s: &str, n: &str| (ws.meta_columns("c", s, n).unwrap().unwrap().stale, ws.meta_table("c", s, n).unwrap().unwrap().stale);
        assert_eq!((stale("s", "a"), stale("t", "b")), ((false, false), (false, false)), "fresh");
        let old = now_ms() - UNLISTED_COLUMNS_TTL_MS - 1000;
        ws.conn.lock().execute("UPDATE meta_columns SET seen_at = ?1", [old]).unwrap();
        assert_eq!(stale("s", "a"), (false, false), "a listed schema's refresh checks it");
        assert_eq!(stale("t", "b"), (true, true), "nothing else would");
        // Described again: fresh.
        ws.meta_put_columns("c", "t", "b", &[col]).unwrap();
        assert_eq!(stale("t", "b"), (false, false));
    }

    #[test]
    fn identity_change_clears_cache() {
        use databrain_auth::AuthMethod;
        let ws = Workspace::open_in_memory().unwrap();
        let mut cfg = ConnectionConfig::new(databrain_connector_core::ConnectorKind::Postgres, AuthMethod::Password { user: "u".into() });
        cfg.host = Some("db1".into());
        ws.meta_check_identity("c", &cfg).unwrap();
        let indexed = crate::KnObject {
            schema: "s".into(),
            name: "t".into(),
            kind: "table".into(),
            comment: None,
            row_estimate: None,
            columns: vec![],
            foreign_keys: vec![],
        };
        ws.kn_upsert_objects("c", std::slice::from_ref(&indexed)).unwrap();
        let note = crate::KnNote {
            id: String::new(),
            connection_id: "c".into(),
            target: Some("s.t".into()),
            body: "t holds test rows".into(),
            author: "me".into(),
            status: crate::NoteStatus::Approved,
            created_at: 0,
            replaces: None,
        };
        ws.kn_save_note(note).unwrap();
        ws.meta_put_schemas("c", None, &[sch("s", None)]).unwrap();
        ws.meta_put_schema("c", "s", &[o("s", "t", ObjectKind::Table)]).unwrap();
        ws.ai_put_rule("c", &crate::ScopeRule { schema: "s".into(), table: String::new(), allow: true }).unwrap();
        cfg.read_only = true;
        assert!(!ws.meta_check_identity("c", &cfg).unwrap(), "nothing cleared");
        assert!(ws.meta_listing("c", "s").unwrap().is_some(), "same server");
        cfg.options.insert("connect_timeout_secs".into(), "90".into());
        cfg.options.insert("idle_disconnect_minutes".into(), "0".into());
        ws.meta_check_identity("c", &cfg).unwrap();
        assert!(ws.meta_listing("c", "s").unwrap().is_some(), "session settings don't change the server");
        assert_eq!(ws.ai_catalog("c").count().unwrap(), 1, "the index stays for the same server");
        assert!(!ws.ai_scope("c").unwrap().is_empty(), "and what the AI may use");
        // How it reaches the server or runs there: the same server.
        for (k, v) in [("warehouse", "WH2"), ("http_path", "/sql/1.0/warehouses/b"), ("tls", "true"), ("trust_cert", "true"), ("passcode", "123456")] {
            cfg.options.insert(k.into(), v.into());
            assert!(!ws.meta_check_identity("c", &cfg).unwrap(), "{k} keeps the cache");
        }
        assert_eq!(ws.ai_catalog("c").count().unwrap(), 1);
        assert!(!ws.ai_scope("c").unwrap().is_empty());
        // An option that may point elsewhere (a role sees other tables; one
        // DataBrain doesn't know counts too): cleared.
        for k in ["role", "some_new_option"] {
            let mut other = cfg.clone();
            other.options.insert(k.into(), "x".into());
            assert_ne!(identity(&other), identity(&cfg), "{k} is part of what the connection points at");
        }
        cfg.host = Some("db2".into());
        assert!(ws.meta_check_identity("c", &cfg).unwrap(), "cleared");
        // What the AI may use was chosen for the old server's schemas: a
        // same-named schema on the new one isn't allowed by it.
        assert!(ws.ai_scope("c").unwrap().is_empty());
        ws.meta_put_schema("c", "s", &[o("s", "t", ObjectKind::Table)]).unwrap();
        assert!(ws.ai_catalog("c").objects().unwrap().is_empty(), "the new server's s.t isn't allowed");
        ws.meta_clear("c").unwrap();
        assert!(ws.meta_listing("c", "s").unwrap().is_none());
        assert!(ws.meta_schemas("c", None).unwrap().is_none());
        assert_eq!(ws.meta_count("c").unwrap(), 0);
        // The AI index described the old server too; the user's notes stay.
        assert_eq!(ws.ai_catalog("c").count().unwrap(), 0);
        assert!(ws.ai_catalog("c").get("s.t").unwrap().is_none());
        assert_eq!(ws.kn_notes("c").unwrap().len(), 1);
    }

    impl Workspace {
        fn delete_connection_cache_for_test(&self, id: &str) {
            self.meta_clear(id).unwrap();
        }
    }

    /// A description is current until DataBrain runs something that may
    /// change the connection's tables; one read before that and saved
    /// after stays stale (also after a restart: the time is saved). A
    /// describe's comment and row estimate fill what the listing lacked.
    #[test]
    fn described_tables_and_changes() {
        let ws = Workspace::open_in_memory().unwrap();
        let col = |n: &str| ColumnInfo { name: n.into(), data_type: "int".into(), nullable: true, is_primary_key: false, default: None, comment: None };
        let listed = DbObject { schema: "s".into(), name: "t".into(), kind: ObjectKind::Table, comment: Some("from the listing".into()), row_estimate: None };
        ws.meta_put_schema("c", "s", std::slice::from_ref(&listed)).unwrap();
        ws.meta_put_table_read_at("c", "s", "t", &[col("id")], Some(&[]), 100).unwrap();
        assert!(ws.meta_described("c", "s", "t").unwrap().is_some());
        assert!(ws.meta_described("c", "s", "T").unwrap().is_none(), "exact names");
        // Without keys known it isn't a description.
        ws.meta_put_table("c", "s", "u", &[col("id")], None).unwrap();
        assert!(ws.meta_described("c", "s", "u").unwrap().is_none());

        ws.meta_tables_may_have_changed(&["c".to_string()], 200).unwrap();
        assert!(ws.meta_described("c", "s", "t").unwrap().is_none(), "changed since");
        assert!(ws.meta_table("c", "s", "t").unwrap().unwrap().stale, "the explorer reads it again too");
        ws.meta_put_table_read_at("c", "s", "t", &[col("id")], Some(&[]), 150).unwrap();
        assert!(ws.meta_described("c", "s", "t").unwrap().is_none(), "read before the change, saved after: still stale");
        // An older change doesn't undo a newer one.
        ws.meta_tables_may_have_changed(&["c".to_string()], 120).unwrap();
        ws.meta_put_table_read_at("c", "s", "t", &[col("id"), col("x")], Some(&[]), 250).unwrap();
        let d = ws.meta_described("c", "s", "t").unwrap().unwrap();
        assert_eq!(d.columns.len(), 2);
        assert_eq!((d.object.comment.as_deref(), d.object.row_estimate), (Some("from the listing"), None));

        ws.meta_put_described_object("c", &DbObject { comment: None, row_estimate: Some(42), ..listed.clone() }).unwrap();
        let o = ws.meta_described("c", "s", "t").unwrap().unwrap().object;
        assert_eq!((o.comment.as_deref(), o.row_estimate), (Some("from the listing"), Some(42)), "a describe without a comment keeps the listing's");
        ws.meta_put_described_object("c", &DbObject { comment: Some("described".into()), row_estimate: None, ..listed }).unwrap();
        let o = ws.meta_described("c", "s", "t").unwrap().unwrap().object;
        assert_eq!((o.comment.as_deref(), o.row_estimate), (Some("described"), Some(42)));
        // Another connection isn't touched.
        ws.meta_put_schema("d", "s", &[DbObject { schema: "s".into(), name: "t".into(), kind: ObjectKind::Table, comment: None, row_estimate: None }]).unwrap();
        ws.meta_put_table_read_at("d", "s", "t", &[col("id")], Some(&[]), 100).unwrap();
        ws.meta_tables_may_have_changed(&["c".to_string()], 300).unwrap();
        assert!(ws.meta_described("d", "s", "t").unwrap().is_some());
    }
}
