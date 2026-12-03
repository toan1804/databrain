use std::sync::{Arc, Mutex};

use databrain_connector_core::{ConnectorError, Result};

use crate::error::map_err;

/// A connection, with the file database it belongs to: whatever still holds
/// the connection (a running query's task too) keeps the file open, and the
/// file closes after its last connection.
pub(crate) struct FileConn {
    pub(crate) conn: duckdb::Connection,
    pub(crate) _db: Option<Arc<FileDb>>,
}

impl std::ops::Deref for FileConn {
    type Target = duckdb::Connection;
    fn deref(&self) -> &duckdb::Connection {
        &self.conn
    }
}

impl std::ops::DerefMut for FileConn {
    fn deref_mut(&mut self) -> &mut duckdb::Connection {
        &mut self.conn
    }
}

/// One opened database file, shared by every session on it in this process.
/// DuckDB allows a file to be opened by one database instance at a time
/// (on Windows even within a process: a second open fails with "File is
/// already open"); sessions are connections to that one instance.
pub(crate) struct FileDb {
    /// The instance's last connection (sessions' connections close first).
    pub(crate) root: Mutex<Option<duckdb::Connection>>,
    pub(crate) key: FileKey,
}

impl Drop for FileDb {
    /// Closes the file (checkpoint, WAL removed), then leaves the registry.
    /// Until then a session opening the file waits (see [`connect_file`])
    /// instead of opening a second instance on a file that is still closing.
    fn drop(&mut self) {
        if let Some(root) = self.root.get_mut().ok().and_then(Option::take) {
            // The WAL is written into the file now: DuckDB may finish closing
            // on a thread of its own, and a new instance would otherwise read
            // a WAL that one deletes.
            if !self.key.1 {
                let _ = root.execute_batch("CHECKPOINT");
            }
            drop(root);
        }
        if let Ok(mut dbs) = FILE_DBS.lock()
            && dbs.get(&self.key).is_some_and(|w| w.strong_count() == 0)
        {
            dbs.remove(&self.key);
        }
    }
}

/// (resolved path, read-only, sandboxed).
pub(crate) type FileKey = (std::path::PathBuf, bool, bool);
pub(crate) static FILE_DBS: std::sync::LazyLock<Mutex<std::collections::HashMap<FileKey, std::sync::Weak<FileDb>>>> =
    std::sync::LazyLock::new(Default::default);

/// How long a session waits for an instance of its file in the other access
/// mode (or, for the assistant's sandbox, the user's instance, and the
/// reverse) to close before it is refused.
const OTHER_MODE_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// A new connection to the database file at `path`, opening it unless a
/// live session already has it open (same access mode). A new instance is
/// prepared with `init` before any session gets it. A sandboxed instance
/// and an open one can't share the file (one instance per file), so asking
/// for one while the other is open fails.
pub(crate) fn connect_file(
    path: &str,
    read_only: bool,
    sandbox: bool,
    init: &dyn Fn(&duckdb::Connection) -> Result<()>,
) -> Result<(duckdb::Connection, Arc<FileDb>)> {
    let p = std::path::Path::new(path);
    // The same key before and after the file exists (the first session may
    // create it): the folder is resolved (links, 8.3 names), not the file.
    let resolved = match (p.parent().filter(|d| !d.as_os_str().is_empty()), p.file_name()) {
        (Some(dir), Some(name)) => std::fs::canonicalize(dir).map(|d| d.join(name)).unwrap_or_else(|_| p.to_path_buf()),
        (None, Some(name)) => std::env::current_dir().map(|d| d.join(name)).unwrap_or_else(|_| p.to_path_buf()),
        _ => p.to_path_buf(),
    };
    let key = (resolved, read_only, sandbox);
    let closing_since = std::time::Instant::now();
    // One decision per look at the registry, made from what `upgrade` sees:
    // the last session can drop its reference at any moment (that needs no
    // lock), so a strong count read earlier says nothing about an upgrade
    // now. An entry that can't be upgraded is an instance closing the file;
    // opening a second one then would read the file while it is written
    // (Linux lets one process open a file twice).
    let mut dbs = loop {
        let dbs = FILE_DBS.lock().map_err(|_| ConnectorError::internal("lock poisoned"))?;
        if let Some(db) = dbs.get(&key).and_then(std::sync::Weak::upgrade) {
            let conn = match db.root.lock().as_deref() {
                Ok(Some(root)) => root.try_clone().map_err(|e| ConnectorError::connection(e.to_string())),
                _ => Err(ConnectorError::internal("the database is closing")),
            };
            // `db` may be the last reference: it closes (and takes the registry) after the guard is released.
            drop(dbs);
            return conn.map(|c| (c, db));
        }
        // An instance of this file (any access mode) whose last session ended.
        let closing = dbs.iter().any(|(k, w)| k.0 == key.0 && w.strong_count() == 0);
        // One in the other access mode may be about to close too: its last
        // session lets go of it a moment after it ends (on another thread),
        // so a session opened right after waits a little for that before
        // the refusal below.
        let other_mode = dbs.keys().any(|k| k.0 == key.0 && k.2 == sandbox && k.1 != read_only);
        // The same for the sandboxed instance and the user's: a tab closed
        // just before the assistant reads the file is still letting go.
        let other_sandbox = dbs.keys().any(|k| k.0 == key.0 && k.2 != sandbox);
        if !closing && !((other_mode || other_sandbox) && closing_since.elapsed() < OTHER_MODE_GRACE) {
            break dbs;
        }
        drop(dbs);
        if closing_since.elapsed() > std::time::Duration::from_secs(30) {
            return Err(ConnectorError::connection(format!("{path} is still being closed; try again in a moment.")));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    if dbs.keys().any(|k| k.0 == key.0 && k.2 != sandbox) {
        return Err(ConnectorError::config(if sandbox {
            format!(
                "{path} is open in DataBrain (a query tab or notebook), so the assistant can't open it in its sandbox (no file or network access). Close those tabs, or let the assistant read files and the network in the connection's AI settings."
            )
        } else {
            format!("The assistant is using {path} right now; try again when it finishes.")
        }));
    }
    // One instance per file: a read-only one next to a read-write one would
    // be a second instance on a file being written (and DuckDB refuses a
    // second configuration of a file it has open). The read-only session
    // can't use the read-write instance either: its access mode is what
    // keeps it read-only.
    if let Some(k) = dbs.keys().find(|k| k.0 == key.0 && k.2 == sandbox && k.1 != read_only) {
        let (open, want) = if k.1 { ("read-only", "read-write") } else { ("read-write", "read-only") };
        return Err(ConnectorError::config(format!(
            "{path} is open {open} in DataBrain (another connection to it), so it can't also be opened {want}. Close the tabs on that connection, or connect to the file the same way."
        )));
    }
    let root = open_file(path, read_only)?;
    init(&root)?;
    let conn = root.try_clone().map_err(|e| ConnectorError::connection(e.to_string()))?;
    let db = Arc::new(FileDb { root: Mutex::new(Some(root)), key: key.clone() });
    dbs.insert(key, Arc::downgrade(&db));
    Ok((conn, db))
}

/// Open `path`, retrying for a moment while an instance that just closed it
/// (in DuckDB's own threads) still has it open or is removing its WAL.
pub(crate) fn open_file(path: &str, read_only: bool) -> Result<duckdb::Connection> {
    let start = std::time::Instant::now();
    loop {
        let c = duckdb::Config::default().access_mode(if read_only { duckdb::AccessMode::ReadOnly } else { duckdb::AccessMode::ReadWrite }).map_err(map_err)?;
        match duckdb::Connection::open_with_flags(path, c) {
            Ok(conn) => return Ok(conn),
            Err(e) => {
                let msg = e.to_string();
                let closing = msg.contains(".wal") || msg.contains("already open");
                if !closing || start.elapsed() > std::time::Duration::from_secs(2) {
                    return Err(ConnectorError::connection(msg));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
}

#[cfg(test)]
mod tests {

    use crate::test_util::*;
    use databrain_auth::AuthMethod;

    use databrain_connector_core::{ConnectionConfig, ConnectorKind};

    /// An instance that can no longer be shared (its last session let go)
    /// is closing: a session opening the file waits for it to leave the
    /// registry instead of opening a second instance on the file.
    #[test]
    fn waits_for_an_instance_that_cannot_be_shared_any_more() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lake.duckdb");
        let key: super::FileKey = (std::fs::canonicalize(dir.path()).unwrap().join("lake.duckdb"), false, false);
        // A registry entry whose instance is closing: it can't be upgraded.
        super::FILE_DBS.lock().unwrap().insert(key.clone(), std::sync::Weak::new());
        let k2 = key.clone();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            super::FILE_DBS.lock().unwrap().remove(&k2);
        });
        let start = std::time::Instant::now();
        let (conn, db) = super::connect_file(path.to_str().unwrap(), false, false, &|_| Ok(())).unwrap();
        assert!(start.elapsed() >= std::time::Duration::from_millis(200), "opened while the other instance was closing");
        closer.join().unwrap();
        conn.execute_batch("create table t as select 1 as x").unwrap();
        drop((conn, db));
        assert!(!super::FILE_DBS.lock().unwrap().contains_key(&key), "closed and left the registry");
    }

    /// A file is open in one access mode at a time: while a read-write
    /// session has it, a read-only one is refused (and the reverse); the same
    /// mode shares the instance, and once the first closes the other opens.
    #[tokio::test]
    async fn a_file_is_not_opened_read_only_and_read_write_at_once() {
        use databrain_connector_core::Connector;
        let dir = tempfile::tempdir().unwrap();
        let mut rw = ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None);
        rw.file_path = Some(dir.path().join("lake.duckdb").to_string_lossy().into_owned());
        let mut ro = rw.clone();
        ro.read_only = true;
        let connect = |cfg: ConnectionConfig| async move {
            crate::DuckdbConnector::new().connect(&cfg, std::sync::Arc::new(databrain_auth::InlineCredentialSource::new(AuthMethod::None, None))).await
        };
        let a = connect(rw.clone()).await.unwrap();
        q(&*a, "create table t as select 1 as x").await;
        let b = connect(rw.clone()).await.unwrap();
        assert_eq!(q(&*b, "select * from t").await.num_rows(), 1, "same mode: shared");
        let e = connect(ro.clone()).await.err().expect("read-only refused while open read-write");
        assert_eq!(e.kind, databrain_connector_core::ErrorKind::Config);
        assert!(e.message.contains("open read-write"), "{}", e.message);
        drop((a, b));
        let c = connect(ro.clone()).await.unwrap();
        assert_eq!(q(&*c, "select * from t").await.num_rows(), 1, "read-only once the other closed");
        let e = connect(rw.clone()).await.err().expect("read-write refused while open read-only");
        assert!(e.message.contains("open read-only"), "{}", e.message);
    }

    /// The other access mode's last session lets go of the file a moment
    /// after it ends (on another thread): a session opened right then waits
    /// for that instead of being refused; one still open is refused after
    /// the wait.
    #[tokio::test(flavor = "multi_thread")]
    async fn waits_a_moment_for_the_other_access_mode_to_close() {
        use databrain_connector_core::Connector;
        let dir = tempfile::tempdir().unwrap();
        let mut rw = ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None);
        rw.file_path = Some(dir.path().join("lake.duckdb").to_string_lossy().into_owned());
        let mut ro = rw.clone();
        ro.read_only = true;
        let connect = |cfg: ConnectionConfig| async move {
            crate::DuckdbConnector::new().connect(&cfg, std::sync::Arc::new(databrain_auth::InlineCredentialSource::new(AuthMethod::None, None))).await
        };
        q(&*connect(rw.clone()).await.unwrap(), "create table t as select 1 as x").await;
        // Read-only, let go 300 ms later on another thread: read-write waits and opens.
        let a = connect(ro.clone()).await.unwrap();
        let later = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(a);
        });
        let b = connect(rw.clone()).await.expect("opened once the read-only instance closed");
        q(&*b, "insert into t values (2)").await;
        later.join().unwrap();
        drop(b);
        // Still open read-only: refused, after the wait.
        let c = connect(ro.clone()).await.unwrap();
        let t = std::time::Instant::now();
        let e = connect(rw.clone()).await.err().expect("refused while open read-only");
        assert!(e.message.contains("open read-only"), "{}", e.message);
        assert!(t.elapsed() >= super::OTHER_MODE_GRACE, "{:?}", t.elapsed());
        drop(c);
    }

    /// The user's instance of a file lets go of it a moment after its last
    /// session ends (on another thread): the assistant's sandboxed session
    /// opened right then waits for that instead of being refused (CI flake
    /// in `chats_sharing_a_sealed_file_see_only_the_outputs_they_name`); one
    /// still open is refused after the wait, and the same the other way.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_sandbox_waits_a_moment_for_the_users_instance_to_close() {
        use databrain_connector_core::Connector;
        let dir = tempfile::tempdir().unwrap();
        let mut user = ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None);
        user.file_path = Some(dir.path().join("lake.duckdb").to_string_lossy().into_owned());
        let mut sealed = user.clone();
        sealed.options.insert(databrain_connector_core::SANDBOX_OPTION.into(), "1".into());
        let connect = |cfg: ConnectionConfig| async move {
            crate::DuckdbConnector::new().connect(&cfg, std::sync::Arc::new(databrain_auth::InlineCredentialSource::new(AuthMethod::None, None))).await
        };
        let a = connect(user.clone()).await.unwrap();
        q(&*a, "create table t as select 1 as x").await;
        let later = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(a);
        });
        let b = connect(sealed.clone()).await.expect("opened once the user's instance closed");
        assert_eq!(q(&*b, "select * from t").await.num_rows(), 1);
        later.join().unwrap();
        // The sandbox still has it: the user's tab is refused, after the wait.
        let t = std::time::Instant::now();
        let e = connect(user.clone()).await.err().expect("refused while the assistant has it");
        assert!(e.message.contains("The assistant is using"), "{}", e.message);
        assert!(t.elapsed() >= super::OTHER_MODE_GRACE, "{:?}", t.elapsed());
        drop(b);
        // The user's tab still open: the sandbox is refused, after the wait.
        let c = connect(user.clone()).await.unwrap();
        let t = std::time::Instant::now();
        let e = connect(sealed.clone()).await.err().expect("refused while open in a tab");
        assert!(e.message.contains("is open in DataBrain"), "{}", e.message);
        assert!(t.elapsed() >= super::OTHER_MODE_GRACE, "{:?}", t.elapsed());
        drop(c);
    }

    /// A transaction opened with BEGIN is reported, so the session isn't
    /// idle-closed or replaced (losing it) and Commit/Rollback show.
    #[tokio::test]
    async fn reports_an_open_transaction() {
        use databrain_connector_core::TxState;
        let s = session(ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None)).await;
        assert_eq!(s.transaction_state(), TxState::None);
        q(&*s, "create table t (x int)").await;
        q(&*s, "begin").await;
        q(&*s, "insert into t values (1)").await;
        assert_eq!(s.transaction_state(), TxState::Open);
        assert!(s.in_transaction());
        q(&*s, "rollback").await;
        assert_eq!(s.transaction_state(), TxState::None);
        assert!(!s.in_transaction());
    }

    /// The explorer's fingerprint changes when a table, a macro or a
    /// sequence is added, and not otherwise.
    #[tokio::test]
    async fn fingerprints_see_tables_macros_and_sequences() {
        let s = session(ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None)).await;
        let fp = || async { s.explorer_fingerprints().await.unwrap().unwrap().get("memory.main").cloned().unwrap_or_default() };
        q(&*s, "create table t (a int)").await;
        let f0 = fp().await;
        assert_eq!(fp().await, f0, "stable");
        q(&*s, "create macro twice(x) as x * 2").await;
        let f1 = fp().await;
        assert_ne!(f1, f0, "a macro");
        q(&*s, "create sequence seq start 1").await;
        let f2 = fp().await;
        assert_ne!(f2, f1, "a sequence");
        q(&*s, "create table u (b int)").await;
        assert_ne!(fp().await, f2, "a table");
    }

    /// A session opening a file that another thread is closing waits for it
    /// to close instead of opening a second instance on it (WAL errors).
    #[tokio::test]
    async fn reopens_a_file_while_it_closes() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None);
        cfg.file_path = Some(dir.path().join("lake.duckdb").to_string_lossy().into_owned());
        for i in 0..30 {
            let s = session(cfg.clone()).await;
            q(&*s, &format!("create table t{i} as select range as x from range(5000)")).await;
            std::thread::spawn(move || drop(s));
            let s2 = session(cfg.clone()).await;
            assert_eq!(q(&*s2, &format!("select count(*) from t{i}")).await.num_rows(), 1);
        }
    }
}
