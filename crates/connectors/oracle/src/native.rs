//! The thin driver: `oracledb`, Oracle's own driver written in Rust, in
//! this process (vendor/oracledb adds a cancel handle, a time limit on the
//! whole connect and errors where it panicked). Nothing to install or
//! download. Servers that require native network encryption, which it
//! doesn't speak, use the go-ora helper instead ([`crate::agent`]).
//!
//! - One call at a time on the connection: a statement holds it while its
//!   rows stream. The driver's calls block, so they run on blocking threads.
//! - A statement that writes is committed when it succeeds (as on the other
//!   drivers). A read-only connection runs each statement in a READ ONLY
//!   transaction of its own, rolled back when the statement ends.
//! - Stop: rows are fetched as they are read, so a stream stops between
//!   fetches. A call in flight is interrupted (in-band break, plain TCP);
//!   a query that hasn't stopped after [`CANCEL_WAIT`], any call on TCPS
//!   (which can't be interrupted) after as long, and a DML or block after
//!   [`DML_STOP_WAIT`] have their connection shut: the tab gets its answer
//!   at once, and the server ends the session when it next uses the
//!   connection (a block may run on until then).
//! - Autocommit: a SELECT … FOR UPDATE's locks last until the session's
//!   next write commits (as on the go-ora helper).
//! - A lost connection (idle timeout, killed session, network) is opened
//!   again for the next call, with the ALTER SESSION statements run on the
//!   old one replayed; catalog queries and pings are run again on it.
//! - The statement cache is off: with it, the driver returned too few rows
//!   or ORA-01002 after another session changed a table (upstream #106).

use crate::error::map_native;
use crate::exec::OUTPUT_MAX_BYTES;
use crate::exec::OUTPUT_MAX_LINES;
use crate::exec::output_notice;
use crate::exec::prepare_sql;
use crate::exec::reads_output;
use crate::native_types;
use databrain_auth::Credential;
use databrain_auth::CredentialSource;
use databrain_connector_core::BatchBuilder;
use databrain_connector_core::CancellationToken;
use databrain_connector_core::ColType;
use databrain_connector_core::ConnectionConfig;
use databrain_connector_core::ConnectorError;
use databrain_connector_core::ExecOptions;
use databrain_connector_core::ExecSummary;
use databrain_connector_core::QueryStream;
use databrain_connector_core::Result;
use databrain_connector_core::StreamEvent;
use databrain_connector_core::StreamSender;
use databrain_connector_core::value::Column;
use oracledb::Connection;
use oracledb::Cursor;
use oracledb::ToDbValue;
use secrecy::ExposeSecret;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

/// How long a stopped query (or any call on TCPS) may take to end before
/// its connection is shut (the next statement opens another). A DML or a
/// block on plain TCP gets [`DML_STOP_WAIT`]: Oracle answers its break once
/// it has rolled it back, which takes about as long as it ran.
pub(crate) const CANCEL_WAIT: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 10_000 });

/// A statement after this long without a call pings first: a connection an
/// idle timeout or a firewall ended is opened again before it runs, rather
/// than failing it.
const IDLE_CHECK: Duration = Duration::from_secs(60);

/// Rows per round trip at most: past about 2,000 servers before 26ai fetch
/// slower and slower (upstream #89). The driver's default is 100.
const FETCH_MAX: u32 = 2000;

/// Each read and write of the connect and sign-in waits at most this long
/// unless the connection sets its own `connect_timeout_secs`. The engine
/// bounds the whole connect too; this ends the blocking thread behind it.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// Where and as whom to sign in (never the password: it is read from the
/// credential source each time).
#[derive(Clone, Debug)]
pub(crate) struct SignIn {
    user: String,
    target: Target,
    timeout: Duration,
    read_only: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Target {
    /// Easy Connect (`host:port/service`, `tcps://…`) or a descriptor.
    Address(String),
    /// A tnsnames.ora alias.
    Alias(String),
}

impl SignIn {
    pub(crate) fn new(cfg: &ConnectionConfig, user: &str) -> Self {
        let target = match cfg.opt("connect_string").map(str::trim).filter(|s| !s.is_empty()) {
            Some(cs) if cs.starts_with('(') || cs.contains('/') || cs.contains(':') => Target::Address(cs.to_string()),
            Some(alias) => Target::Alias(alias.to_string()),
            None => {
                let host = cfg.host_or_default();
                // An IPv6 address is written in brackets.
                let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() };
                let service = cfg.opt("service_name").or(cfg.database.as_deref().filter(|d| !d.is_empty())).unwrap_or("FREEPDB1");
                Target::Address(format!("{host}:{}/{service}", cfg.port.unwrap_or(1521)))
            }
        };
        let timeout =
            cfg.opt(databrain_connector_core::CONNECT_TIMEOUT_OPTION).and_then(|v| v.trim().parse().ok()).map(Duration::from_secs).unwrap_or(CONNECT_TIMEOUT);
        SignIn { user: user.to_string(), target, timeout, read_only: cfg.read_only }
    }

    /// The server, for remembering which need the helper (no secret in it).
    pub(crate) fn key(&self) -> String {
        format!("{:?}", self.target)
    }

    /// The driver's settings (`new_password`: set as it signs in).
    fn config(&self, password: &str, new_password: Option<&str>) -> Result<oracledb::Config> {
        let base = || {
            let c = oracledb::Config::default()
                .set_credentials(&self.user, password)
                .set_stmtcachesize(0)
                .set_transport_connect_timeout(Some(self.timeout))
                .set_driver_name("DataBrain");
            match new_password {
                Some(n) => c.set_new_password(n),
                None => c,
            }
        };
        match &self.target {
            Target::Address(cs) => base().set_connect_string(cs).map_err(map_native),
            Target::Alias(alias) => {
                // Where the go-ora helper looks too, so both reach the same server.
                let mut failed = None;
                for dir in tns_dirs() {
                    if !std::path::Path::new(&dir).join("tnsnames.ora").is_file() {
                        continue;
                    }
                    match base().set_config_dir(&dir).set_connect_string(alias) {
                        Ok(c) => return Ok(c),
                        Err(e) if matches!(e.kind(), oracledb::ErrorKind::TnsAliasNotFound(..)) => {}
                        Err(e) => failed = Some(map_native(e)),
                    }
                }
                Err(failed.unwrap_or_else(|| {
                    ConnectorError::config(format!(
                        "TNS alias {alias:?} not found (looked for tnsnames.ora in TNS_ADMIN, ORACLE_HOME/network/admin, ~/.oracle)"
                    ))
                }))
            }
        }
    }
}

/// The folders searched for tnsnames.ora, in order.
fn tns_dirs() -> Vec<String> {
    let mut dirs = Vec::new();
    if let Some(d) = std::env::var_os("TNS_ADMIN").filter(|d| !d.is_empty()) {
        dirs.push(d.to_string_lossy().into_owned());
    }
    if let Some(d) = std::env::var_os("ORACLE_HOME").filter(|d| !d.is_empty()) {
        dirs.push(std::path::Path::new(&d).join("network").join("admin").to_string_lossy().into_owned());
    }
    if let Some(h) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        dirs.push(std::path::Path::new(&h).join(".oracle").to_string_lossy().into_owned());
    }
    dirs
}

/// The password `creds` holds.
async fn password(creds: &dyn CredentialSource) -> Result<String> {
    match creds.get().await? {
        Credential::Password { password, .. } => Ok(password.expose_secret().to_string()),
        _ => Err(ConnectorError::config("Oracle requires user/password authentication")),
    }
}

/// Whether the driver refused the server for wanting native network
/// encryption (the go-ora helper speaks it).
pub(crate) fn needs_encryption(e: &oracledb::Error) -> bool {
    matches!(e.kind(), oracledb::ErrorKind::NotImplemented(m) if m.contains("native network encryption"))
}

/// Signs in (blocking), and sets the session up as the other drivers do.
fn connect(sign_in: &SignIn, password: &str, new_password: Option<&str>) -> std::result::Result<Connection, Failure> {
    let config = sign_in.config(password, new_password).map_err(Failure::Other)?;
    let c = oracledb::connect(config)?;
    // One round trip: dates as ISO text in the session's own conversions,
    // and put_line output kept for the app to read after each block or CALL.
    let _ = c.execute("begin execute immediate q'[alter session set nls_date_format = 'YYYY-MM-DD HH24:MI:SS']'; dbms_output.enable(null); end;", &[]);
    Ok(c)
}

/// A call's failure: the driver's (mapped when told) or one of ours.
pub(crate) enum Failure {
    Driver(oracledb::Error),
    Other(ConnectorError),
    /// The driver panicked: its connection may be anywhere in a reply.
    Panic,
    /// An error after which the connection is closed (see [`Failure::unsure`]).
    Reset(ConnectorError),
}

impl From<oracledb::Error> for Failure {
    fn from(e: oracledb::Error) -> Self {
        Failure::Driver(e)
    }
}

impl From<ConnectorError> for Failure {
    fn from(e: ConnectorError) -> Self {
        Failure::Other(e)
    }
}

impl Failure {
    /// The connection can't be used again.
    fn lost(&self) -> bool {
        matches!(self, Failure::Panic) || matches!(self, Failure::Driver(e) if lost(e))
    }

    /// The connection may be out of step with the server (the driver gave
    /// up in the middle of a reply): it is closed, and the next call opens
    /// another. The error is told as it is.
    fn unsure(&self) -> bool {
        matches!(self, Failure::Reset(_)) || matches!(self, Failure::Driver(e) if out_of_step(e))
    }
    fn into_error(self) -> ConnectorError {
        match self {
            Failure::Driver(e) => map_native(e),
            Failure::Other(e) => e,
            Failure::Panic => ConnectorError::internal("the Oracle driver failed (it panicked)"),
            Failure::Reset(e) => e,
        }
    }
}

/// The connection is gone (network, a killed session, an idle timeout, a
/// break that failed): reopened for the next call.
pub(crate) fn lost(e: &oracledb::Error) -> bool {
    use oracledb::ErrorKind as K;
    match e.kind() {
        K::DeadConnection | K::NotConnected | K::UnableToRecover | K::LockPoisoned | K::StreamOperation | K::TlsOperation => true,
        // end-of-file on channel, not connected, connection lost, not logged
        // on, session killed, instance shut down, idle time exceeded
        K::DbError(d) => matches!(d.code(), 3113 | 3114 | 3135 | 1012 | 28 | 1092 | 2396),
        _ => false,
    }
}

/// The driver stopped reading a reply partway (a value it can't decode, a
/// message it doesn't know): before 23ai the server doesn't mark where a
/// reply ends, so the rest of it would be read as the next call's answer.
pub(crate) fn out_of_step(e: &oracledb::Error) -> bool {
    use oracledb::ErrorKind as K;
    matches!(
        e.kind(),
        K::NotImplemented(_)
            | K::UnsupportedDbType(_)
            | K::UnknownTtcMessageType(..)
            | K::UnknownServerSidePiggyback(_)
            | K::UnexpectedResult
            | K::UnexpectedError
            | K::OutOfData
            | K::InvalidEncodedString
            | K::InvalidEncodedVector
            | K::InvalidOsonEncodedBytes
            | K::InvalidOracleNumber(_)
            | K::UnsupportedOsonNodeType(_)
            | K::UnsupportedOsonVersion(_)
            | K::UnsupportedTdsType(_)
            | K::UnsupportedVectorFormat(_)
            | K::UnsupportedVectorVersion(_)
            | K::UnsupportedObjectMetadataType(_)
            | K::IntegerTooLarge(..)
            | K::UnexpectedNegativeInteger
    )
}

/// The open connection and what a new one needs.
struct Slot {
    /// None: lost (reopened by the next call).
    conn: Option<Connection>,
    state: State,
}

/// What the session keeps besides the connection.
#[derive(Default)]
struct State {
    /// ALTER SESSION statements that ran, replayed on a new connection.
    setup: Vec<Setup>,
    /// Queries known to have no XMLTYPE column ([`PLAIN_MAX`]).
    plain: std::collections::HashSet<String>,
}

struct Shared {
    /// Held by the call that runs (one at a time).
    slot: Mutex<Slot>,
    /// `slot.conn` is None (read without the lock a statement may hold).
    lost: AtomicBool,
    /// When the last call ended, in ms since `epoch`.
    used_ms: AtomicU64,
    epoch: Instant,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        match self.slot.lock() {
            Ok(g) => g,
            // A call panicked: its connection may be anywhere in a reply.
            Err(p) => {
                let mut g = p.into_inner();
                g.conn = None;
                self.lost.store(true, Ordering::SeqCst);
                self.slot.clear_poison();
                g
            }
        }
    }

    fn touch(&self) {
        self.used_ms.store(self.epoch.elapsed().as_millis() as u64, Ordering::SeqCst);
    }

    fn idle(&self) -> Duration {
        self.epoch.elapsed().saturating_sub(Duration::from_millis(self.used_ms.load(Ordering::SeqCst)))
    }

    /// Runs `f` on the connection as `call`: not at all when the caller
    /// gave up while it waited. A lost connection is dropped.
    fn with<T>(&self, call: &Call, f: impl FnOnce(&Connection, &mut State) -> std::result::Result<T, Failure>) -> std::result::Result<T, Failure> {
        let mut slot = self.lock();
        let slot = &mut *slot;
        let Some(conn) = slot.conn.as_ref() else {
            return Err(Failure::Other(lost_error()));
        };
        if !call.begin(conn) {
            return Err(Failure::Other(ConnectorError::cancelled()));
        }
        // A panic leaves the connection where it was in a reply: dropped.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(conn, &mut slot.state))).unwrap_or(Err(Failure::Panic));
        call.end();
        self.touch();
        let aborted = call.aborted.load(Ordering::SeqCst);
        if aborted || matches!(&r, Err(f) if f.lost() || f.unsure()) {
            slot.conn = None;
            self.lost.store(true, Ordering::SeqCst);
        }
        if aborted && r.is_err() {
            return Err(Failure::Other(ConnectorError::cancelled_session_ended()));
        }
        r
    }
}

fn lost_error() -> ConnectorError {
    ConnectorError::connection("The connection to Oracle was lost")
}

/// One call's state, shared with whoever may stop it.
#[derive(Default)]
struct Call {
    /// It holds the connection (a stop now interrupts it).
    running: AtomicBool,
    /// Its caller stopped waiting, or Stop was pressed: it doesn't start.
    abandoned: AtomicBool,
    /// Its connection was shut to end it.
    aborted: AtomicBool,
    handle: Mutex<Option<oracledb::CancelHandle>>,
}

impl Call {
    /// Running first, then the check: a stop in between sees it running and
    /// interrupts it, or it sees the stop.
    fn begin(&self, conn: &Connection) -> bool {
        *self.handle.lock().unwrap_or_else(|e| e.into_inner()) = conn.cancel_handle().ok();
        self.running.store(true, Ordering::SeqCst);
        if self.abandoned.load(Ordering::SeqCst) {
            self.end();
            return false;
        }
        true
    }

    fn end(&self) {
        self.running.store(false, Ordering::SeqCst);
        *self.handle.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// The handle while it runs, held: [`Self::end`] waits for it, so the
    /// next call on the connection can't start in between and be the one
    /// stopped.
    fn running_handle(&self) -> Option<MutexGuard<'_, Option<oracledb::CancelHandle>>> {
        let g = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        (self.running.load(Ordering::SeqCst) && g.is_some()).then_some(g)
    }

    /// Stops it: interrupts the call in flight; false when that can't be
    /// done (TCPS, or nothing in flight just now).
    fn interrupt(&self) -> bool {
        self.abandoned.store(true, Ordering::SeqCst);
        self.running_handle().and_then(|g| g.as_ref().map(|h| h.cancel().unwrap_or(false))).unwrap_or(false)
    }

    /// It runs on a connection whose calls can't be interrupted (TCPS).
    fn unbreakable(&self) -> bool {
        self.running_handle().is_some_and(|g| g.as_ref().is_some_and(|h| !h.supports_interrupt()))
    }

    /// Shuts its connection: the call fails at once.
    fn abort(&self) {
        if let Some(g) = self.running_handle()
            && let Some(h) = g.as_ref()
        {
            self.aborted.store(true, Ordering::SeqCst);
            h.abort();
        }
    }
}

/// Stops the call when its caller stops waiting (a cancelled catalog
/// query), as Stop does a query ([`stop`]).
struct StopOnDrop {
    call: Arc<Call>,
    done: CancellationToken,
    armed: bool,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.call.abandoned.store(true, Ordering::SeqCst);
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(stop(self.call.clone(), self.done.clone(), true));
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> std::result::Result<T, Failure> + Send + 'static) -> std::result::Result<T, Failure> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(Failure::Other(ConnectorError::internal(format!("the Oracle driver failed: {e}")))))
}

/// A read run on the connection, maybe again on a new one.
type Read<T> = Arc<dyn Fn(&Connection) -> std::result::Result<T, Failure> + Send + Sync>;

/// A thin connection.
pub(crate) struct Native {
    sign_in: SignIn,
    creds: Arc<dyn CredentialSource>,
    shared: Arc<Shared>,
}

/// What opening a connection gave.
pub(crate) enum Opened {
    Native(Native),
    /// The server requires native network encryption.
    NeedsEncryption,
}

/// Signs in as `user` with `pw` (read from `creds`, which is read again to
/// reconnect). On a read-only connection nothing is begun yet: each
/// statement begins its own READ ONLY transaction.
pub(crate) async fn open(cfg: &ConnectionConfig, user: &str, pw: String, creds: Arc<dyn CredentialSource>) -> Result<Opened> {
    let sign_in = SignIn::new(cfg, user);
    let s = sign_in.clone();
    match blocking(move || connect(&s, &pw, None)).await {
        Ok(conn) => {
            let shared = Shared {
                slot: Mutex::new(Slot { conn: Some(conn), state: State::default() }),
                lost: AtomicBool::new(false),
                used_ms: AtomicU64::new(0),
                epoch: Instant::now(),
            };
            Ok(Opened::Native(Native { sign_in, creds, shared: Arc::new(shared) }))
        }
        Err(Failure::Driver(e)) if needs_encryption(&e) => Ok(Opened::NeedsEncryption),
        Err(f) => Err(f.into_error()),
    }
}

/// Signs in with the expired password in `creds`, setting `new` as it
/// does (an expired password allows that, and nothing else), then signs
/// out. False: the server requires native network encryption.
pub(crate) async fn change_expired_password(cfg: &ConnectionConfig, user: &str, pw: &str, new: &str) -> Result<bool> {
    let sign_in = SignIn::new(cfg, user);
    let (pw, new) = (pw.to_string(), new.to_string());
    match blocking(move || connect(&sign_in, &pw, Some(&new))).await {
        // Signed in: the password has changed (a failed sign-out doesn't
        // say otherwise, or the app wouldn't save the new one).
        Ok(conn) => {
            drop(conn);
            Ok(true)
        }
        Err(Failure::Driver(e)) if needs_encryption(&e) => Ok(false),
        Err(f) => Err(f.into_error()),
    }
}

impl Native {
    pub(crate) fn read_only(&self) -> bool {
        self.sign_in.read_only
    }

    /// Opens the connection again when it was lost, replaying the session's settings.
    async fn reconnect(&self) -> Result<()> {
        if !self.shared.lost.load(Ordering::SeqCst) {
            return Ok(());
        }
        let pw = password(self.creds.as_ref()).await?;
        let (sign_in, shared) = (self.sign_in.clone(), self.shared.clone());
        blocking(move || {
            let mut slot = shared.lock();
            if slot.conn.is_some() {
                return Ok(()); // another call did
            }
            let conn = connect(&sign_in, &pw, None)?;
            // A setting that can't be set again: the session ends rather
            // than run statements with other settings (an unqualified name
            // in another schema). The engine opens a new one, without them.
            for s in &slot.state.setup {
                if let Err(e) = conn.execute(&s.sql, &[]) {
                    return Err(Failure::Other(ConnectorError::connection(format!(
                        "the new connection couldn't take this session's setting again ({}: {}); the next statement starts a new session without the tab's ALTER SESSION settings",
                        s.sql.trim(),
                        map_native(e).message
                    ))));
                }
            }
            slot.state.plain.clear();
            slot.conn = Some(conn);
            shared.lost.store(false, Ordering::SeqCst);
            shared.touch();
            Ok(())
        })
        .await
        .map_err(|f| {
            let e = f.into_error();
            ConnectorError::connection(format!("The connection to Oracle was lost and opening it again failed: {}", e.message))
        })
    }

    /// Before a call: a lost connection is opened again, and one idle for a
    /// while is checked first.
    async fn ready(&self) -> Result<()> {
        if !self.shared.lost.load(Ordering::SeqCst) && self.shared.idle() > IDLE_CHECK {
            let _ = self.call(|c, _| Ok(c.ping()?)).await;
        }
        self.reconnect().await
    }

    /// Runs `f` on the connection on a blocking thread; a caller that stops
    /// waiting stops it.
    async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection, &mut State) -> std::result::Result<T, Failure> + Send + 'static,
    ) -> std::result::Result<T, Failure> {
        let call = Arc::new(Call::default());
        let done = CancellationToken::new();
        let mut guard = StopOnDrop { call: call.clone(), done: done.clone(), armed: true };
        let shared = self.shared.clone();
        let r = blocking(move || {
            let _done = done.drop_guard();
            shared.with(&call, f)
        })
        .await;
        guard.armed = false;
        r
    }

    /// [`Self::call`] that `cancel` stops as Stop does a DML ([`stop`]); its
    /// answer is the call's own (a stop that came after it committed says so).
    async fn call_stoppable<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection, &mut State) -> std::result::Result<T, Failure> + Send + 'static,
        cancel: CancellationToken,
    ) -> std::result::Result<T, Failure> {
        let call = Arc::new(Call::default());
        let done = CancellationToken::new();
        tokio::spawn(watch_stop(call.clone(), cancel.clone(), done.clone(), false));
        let mut guard = StopOnDrop { call: call.clone(), done: done.clone(), armed: true };
        let shared = self.shared.clone();
        let r = blocking(move || {
            let _done = done.drop_guard();
            if cancel.is_cancelled() {
                call.abandoned.store(true, Ordering::SeqCst);
            }
            shared.with(&call, f)
        })
        .await;
        guard.armed = false;
        r
    }

    /// [`Self::call`] that, when the connection turns out lost, is run
    /// again on a new one (reads only: catalog queries, pings).
    async fn read<T: Send + 'static>(&self, f: Read<T>) -> Result<T> {
        self.ready().await?;
        let g = f.clone();
        match self.call(move |c, _| g(c)).await {
            Err(e) if !e.unsure() && (e.lost() || self.shared.lost.load(Ordering::SeqCst)) => {
                self.reconnect().await?;
                self.call(move |c, _| f(c)).await.map_err(Failure::into_error)
            }
            r => r.map_err(Failure::into_error),
        }
    }

    pub(crate) async fn ping(&self) -> Result<()> {
        self.read(Arc::new(|c| Ok(c.ping()?))).await
    }

    /// A catalog query's rows as text (`binds`: named).
    pub(crate) async fn text(&self, sql: &str, binds: &[(&str, Option<String>)]) -> Result<Vec<Vec<Option<String>>>> {
        let sql = sql.to_string();
        let binds: Vec<(String, Option<String>)> = binds.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        self.read(Arc::new(move |c| {
            let fetch = crate::schema::METADATA_FETCH;
            let st = c.statement(&sql)?.fetch_array_size(fetch).prefetch_rows(fetch).build()?;
            let named: Vec<(&str, &dyn ToDbValue)> = binds.iter().map(|(k, v)| (k.as_str(), v as &dyn ToDbValue)).collect();
            let cursor = if named.is_empty() { st.query(&[])? } else { st.query_named(&named)? };
            let n = cursor.columns().len();
            let mut out = Vec::new();
            for row in cursor {
                let mut row = row?;
                let mut values = Vec::with_capacity(n);
                for i in 0..n {
                    values.push(native_types::text(whole(row.take_value(i).ok().flatten())?));
                }
                out.push(values);
            }
            Ok(out)
        }))
        .await
    }

    pub(crate) async fn server_version(&self) -> Result<String> {
        for sql in ["select banner from v$version where rownum = 1", "select 'Oracle ' || version from product_component_version where rownum = 1"] {
            if let Ok(rows) = self.text(sql, &[]).await
                && let Some(v) = rows.into_iter().next().and_then(|r| r.into_iter().next().flatten())
            {
                return Ok(v);
            }
        }
        self.read(Arc::new(|c| Ok(format!("Oracle {}", c.version()?)))).await
    }

    /// Array DML: `sql` run once with every row's values bound (one round
    /// trip), as text the session reads. Committed when it succeeds; a
    /// failed call is rolled back, so it keeps none of its rows (those
    /// before the failing one would otherwise commit with the next statement).
    pub(crate) async fn insert_array(&self, sql: &str, columns: Vec<Vec<Option<String>>>, cancel: CancellationToken) -> Result<u64> {
        self.ready().await?;
        let sql = sql.to_string();
        let stopped = cancel.clone();
        let run = self.call_stoppable(
            move |c, _| {
                let rows = columns.first().map_or(0, Vec::len);
                let values: Vec<Vec<&dyn ToDbValue>> = (0..rows).map(|r| columns.iter().map(|col| &col[r] as &dyn ToDbValue).collect()).collect();
                let params: Vec<&[&dyn ToDbValue]> = values.iter().map(Vec::as_slice).collect();
                match c.execute_batch(&sql, &params[..]) {
                    Ok(r) => match c.commit() {
                        Ok(()) => Ok(r.rows_affected()),
                        Err(e) => {
                            let _ = c.rollback();
                            Err(e.into())
                        }
                    },
                    Err(e) => {
                        if !lost(&e) {
                            let _ = c.rollback();
                        }
                        Err(e.into())
                    }
                }
            },
            cancel,
        );
        match run.await {
            Ok(n) => Ok(n),
            Err(_) if stopped.is_cancelled() => Err(ConnectorError::cancelled()),
            Err(f) => Err(f.into_error()),
        }
    }

    /// Runs a statement, streaming its rows.
    pub(crate) async fn execute(&self, sql: &str, opts: ExecOptions) -> Result<QueryStream> {
        let (sql, _) = prepare_sql(sql);
        if sql.trim().is_empty() {
            return Err(ConnectorError::query("There is no statement to run"));
        }
        self.ready().await?;
        let sql = sql.to_string();
        let (tx, stream) = QueryStream::channel(4);
        let call = Arc::new(Call::default());
        let done = CancellationToken::new();
        let is_query = matches!(databrain_connector_core::sql::leading_keyword(&sql).as_str(), "SELECT" | "WITH") || sql.trim_start().starts_with('(');
        tokio::spawn(watch_stop(call.clone(), opts.cancel.clone(), done.clone(), is_query));
        let (shared, read_only) = (self.shared.clone(), self.sign_in.read_only);
        tokio::task::spawn_blocking(move || {
            let _done = done.drop_guard();
            // Stopped while another statement held the session: it never runs.
            if opts.cancel.is_cancelled() {
                call.abandoned.store(true, Ordering::SeqCst);
            }
            let r = shared.with(&call, |c, state| run(c, &sql, &opts, &tx, read_only, state));
            if let Err(f) = r {
                let lost = f.lost();
                let e = f.into_error();
                let e = if e.is_cancelled() || !opts.cancel.is_cancelled() { e } else { ConnectorError::cancelled() };
                // The session stays (its settings are replayed on a new
                // connection): the statement may have run, so it isn't run again.
                let e = if lost && !e.is_cancelled() {
                    let told = ConnectorError::query(format!(
                        "{}\n\nThe connection to Oracle was lost while the statement ran; the next statement opens it again (with this tab's ALTER SESSION settings). Check whether it ran before running it again.",
                        e.message
                    ));
                    match e.code {
                        Some(code) => told.with_code(code),
                        None => told,
                    }
                } else {
                    e
                };
                tx.blocking_send(Err(e));
            }
        });
        Ok(stream)
    }
}

/// Stops the statement `call` runs when `cancel` fires ([`stop`]).
async fn watch_stop(call: Arc<Call>, cancel: CancellationToken, done: CancellationToken, is_query: bool) {
    tokio::select! {
        _ = cancel.cancelled() => stop(call, done, is_query).await,
        _ = done.cancelled() => {}
    }
}

/// How long a stopped DML or block whose break was sent may take to end
/// (Oracle answers once it has rolled back, which takes about as long as it
/// ran) before its connection is shut too: Stop then gives the tab back,
/// and the next statement opens a new session (with its settings).
const DML_STOP_WAIT: Duration = Duration::from_millis(if cfg!(test) { 2_000 } else { 60_000 });

/// Stops `call` until it ends (`done`). Its call in flight is interrupted;
/// between two calls (a fetch to come, a block's output read) there is
/// none, so it is tried again until one is sent. A query not ended within
/// [`CANCEL_WAIT`], a call that can't be interrupted (TCPS) after as long,
/// and a DML or block after [`DML_STOP_WAIT`], have their connection shut:
/// the call ends at once (the server ends the session when it next uses
/// the connection; a block may run on until then).
async fn stop(call: Arc<Call>, done: CancellationToken, is_query: bool) {
    let started = tokio::time::Instant::now();
    let mut sent = false;
    loop {
        if !sent {
            let c = call.clone();
            sent = tokio::task::spawn_blocking(move || c.interrupt()).await.unwrap_or(false);
        }
        let c = call.clone();
        let unbreakable = tokio::task::spawn_blocking(move || c.unbreakable()).await.unwrap_or(false);
        let waited = started.elapsed();
        let limit = if is_query || unbreakable || !sent { CANCEL_WAIT } else { DML_STOP_WAIT };
        // A DML or block whose break wasn't sent yet (between its calls)
        // gets the longer wait once it is.
        if waited >= limit && (is_query || unbreakable || sent) {
            let c = call.clone();
            let _ = tokio::task::spawn_blocking(move || c.abort()).await;
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
            _ = done.cancelled() => return,
        }
    }
}

/// `select /*+ no_merge(q) */ <list> from (<stmt>) q<tail>`. The newline
/// ends a trailing `--` comment; NO_MERGE keeps the conversions on the rows
/// as they are fetched (merged, Oracle converted every row before an
/// ORDER BY: 10,000 XML documents took 24 s, then ORA-04036).
fn wrap(list: &str, stmt: &str, tail: &str) -> String {
    format!("select /*+ no_merge(q) */ {list} from (\n{stmt}\n) q{tail}")
}

fn unreadable(e: &oracledb::Error) -> bool {
    matches!(e.kind(), oracledb::ErrorKind::UnsupportedDbType(t) if t.name() == "DB_TYPE_XMLTYPE")
}

/// The select list that serializes `columns`' XMLTYPE columns on the
/// server, and the type to show for them. None: no XMLTYPE column, or one
/// the list can't name (no name, a quote in it, two of one name).
fn xml_list(columns: &[oracledb::Metadata]) -> Option<(String, HashMap<usize, String>)> {
    if !columns.iter().any(|m| m.db_type().name() == "DB_TYPE_XMLTYPE") {
        return None;
    }
    let mut list = Vec::new();
    let mut labels = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for (i, m) in columns.iter().enumerate() {
        let name = m.name();
        if name.is_empty() || name.contains('"') || !seen.insert(name) {
            return None;
        }
        let q = format!("q.\"{name}\"");
        if m.db_type().name() == "DB_TYPE_XMLTYPE" {
            list.push(format!("xmlserialize(content {q} as clob) as \"{name}\""));
            labels.insert(i, "XMLTYPE".to_string());
        } else {
            list.push(format!("{q} as \"{name}\""));
        }
    }
    Some((list.join(", "), labels))
}

/// Opens `wrap(list, sql)`.
fn open_wrapped(conn: &Connection, sql: &str, list: &str, fetch: u32) -> std::result::Result<Cursor, Failure> {
    Ok(conn.statement(&wrap(list, sql, ""))?.fetch_array_size(fetch).prefetch_rows(fetch).build()?.query(&[])?)
}

/// A LOB's whole value (an XMLTYPE too large to come inline comes as a
/// CLOB): read now, one round trip. A BFILE stays a reference.
fn whole(v: Option<oracledb::DbValue>) -> std::result::Result<Option<oracledb::DbValue>, Failure> {
    use oracledb::DbValue;
    match v {
        Some(DbValue::Lob(mut l)) if l.bfile_name().is_none() && l.db_type().name() != "DB_TYPE_BFILE" => {
            let bytes = l.read_whole()?;
            Ok(Some(if l.db_type().name() == "DB_TYPE_BLOB" {
                DbValue::Bytes(bytes)
            } else {
                DbValue::String(String::from_utf8(bytes).map_err(|e| ConnectorError::query(format!("a CLOB isn't valid text: {e}")))?)
            }))
        }
        v => Ok(v),
    }
}

/// What to tell when an XMLTYPE value couldn't be read.
fn unreadable_hint(cause: &str) -> ConnectorError {
    ConnectorError::query(format!(
        "{cause}\n\nThe thin Oracle driver can't read one of this result's XMLTYPE values. \
         Convert the column in the query, e.g. xmlserialize(content col as clob), or switch the connection's driver to Instant Client."
    ))
}

/// Queries known to have no XMLTYPE column (per connection), so they aren't
/// parsed apart again: forgotten after a statement that may change what a
/// name stands for (DDL, ALTER SESSION, a block), and past this many.
const PLAIN_MAX: usize = 512;

/// Opens the query `st` (`sql`). A query seen for the first time is parsed
/// first (one round trip, nothing runs): its XMLTYPE columns are then
/// serialized on the server, so their values come with the rows (the
/// driver reads XMLTYPE too, but a large one stored as a CLOB comes as a
/// locator: a round trip per value). Should an XMLTYPE value be one the
/// driver can't decode, it runs again that way.
fn open_query(
    conn: &Connection,
    mut st: oracledb::Statement,
    sql: &str,
    fetch: u32,
    plain: &mut std::collections::HashSet<String>,
) -> std::result::Result<(Cursor, HashMap<usize, String>), Failure> {
    if !plain.contains(sql) {
        st.ensure_fully_parsed()?;
        match xml_list(st.out_metadata()) {
            Some((list, labels)) => {
                drop(st);
                // Can't be wrapped (WITH FUNCTION, FOR UPDATE…): read as it
                // is. Not after a stop or with the connection gone.
                match open_wrapped(conn, sql, &list, fetch) {
                    Ok(c) => return Ok((c, labels)),
                    Err(f) if f.lost() || f.unsure() => return Err(f),
                    Err(Failure::Driver(e)) if e.db_error_code() == Some(1013) => return Err(Failure::Driver(e)),
                    Err(_) => st = conn.statement(sql)?.fetch_array_size(fetch).prefetch_rows(fetch).build()?,
                }
            }
            None => {
                if plain.len() >= PLAIN_MAX {
                    plain.clear();
                }
                plain.insert(sql.to_string());
            }
        }
    }
    match st.query(&[]) {
        Ok(c) => Ok((c, HashMap::new())),
        // An XMLTYPE value the driver can't decode (the connection is
        // closed: it stopped partway through the reply).
        Err(e) if unreadable(&e) => Err(Failure::Reset(unreadable_hint(&map_native(e).message))),
        Err(e) => Err(e.into()),
    }
}

/// Reads the DBMS_OUTPUT lines the last statement wrote (in one round trip:
/// a CLOB from a function in the query, read inline), up to the caps;
/// errors end the reading: the output is a convenience, never the
/// statement's failure. The text starts with 1 when lines were left.
const OUTPUT_QUERY: &str = "with function dbr_output return clob is \
     l varchar2(32767); s integer := 0; n integer := 0; r clob; more varchar2(1) := '0'; \
     begin dbms_lob.createtemporary(r, true); \
     loop if n >= 10000 or dbms_lob.getlength(r) >= 1048576 then more := '1'; exit; end if; \
     dbms_output.get_line(l, s); exit when s <> 0; \
     if l is not null then dbms_lob.writeappend(r, length(l), l); end if; \
     dbms_lob.writeappend(r, 1, chr(10)); n := n + 1; end loop; \
     return more || r; end; \
     select dbr_output() from dual";

fn read_output(conn: &Connection) -> Option<String> {
    let mut rows = conn.query(OUTPUT_QUERY, &[]).ok()?;
    let mut row = rows.next()?.ok()?;
    let text: String = row.take::<Option<String>>(0).ok().flatten()?;
    output_lines(&text)
}

/// The notice for [`OUTPUT_QUERY`]'s text.
fn output_lines(text: &str) -> Option<String> {
    let (flag, body) = text.split_at(text.len().min(1));
    let mut more = flag == "1";
    let (mut lines, mut bytes) = (Vec::new(), 0);
    if !body.is_empty() {
        for l in body.strip_suffix('\n').unwrap_or(body).split('\n') {
            if lines.len() >= OUTPUT_MAX_LINES || bytes + l.len() > OUTPUT_MAX_BYTES {
                more = true;
                break;
            }
            bytes += l.len();
            lines.push(l.to_string());
        }
    }
    output_notice(&lines, more)
}

/// Runs one statement on `conn` (blocking), streaming to `tx`.
fn run(conn: &Connection, sql: &str, opts: &ExecOptions, tx: &StreamSender, read_only: bool, state: &mut State) -> std::result::Result<(), Failure> {
    // Read-only: a new READ ONLY transaction per statement, so each reads
    // the data as it is now and a COMMIT run in it can't leave the session
    // writable; rolled back as it ends (what a block wrote after a COMMIT
    // inside it isn't kept, nor holds locks).
    if read_only {
        match conn.execute("set transaction read only", &[]) {
            // A transaction left open (the rollback after a statement
            // failed): ended, then begun as READ ONLY.
            Err(e) if e.db_error_code() == Some(1453) => {
                conn.rollback()?;
                conn.execute("set transaction read only", &[])?;
            }
            r => {
                r?;
            }
        }
    }
    let r = run_in(conn, sql, opts, tx, read_only, state);
    if read_only {
        let _ = conn.rollback();
    }
    r
}

fn run_in(conn: &Connection, sql: &str, opts: &ExecOptions, tx: &StreamSender, read_only: bool, state: &mut State) -> std::result::Result<(), Failure> {
    let batch = opts.batch_size.clamp(1, 10_000);
    let fetch = (batch as u32).clamp(100, FETCH_MAX);
    let st = conn.statement(sql)?.fetch_array_size(fetch).prefetch_rows(fetch).build()?;
    if !st.is_query() {
        return exec(conn, st, sql, tx, read_only, state);
    }
    let (cursor, labels) = open_query(conn, st, sql, fetch, &mut state.plain)?;
    let cols: Vec<Column> = cursor
        .columns()
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let mut c = native_types::column(m);
            if let Some(l) = labels.get(&i) {
                c.db_type = l.clone();
            }
            c
        })
        .collect();
    let types: Vec<ColType> = cols.iter().map(|c| c.col_type).collect();
    let mut b = BatchBuilder::new(&cols, batch);
    if !tx.blocking_send(Ok(StreamEvent::Schema(b.schema()))) {
        return Ok(());
    }
    for (n, row) in cursor.enumerate() {
        if opts.max_rows.is_some_and(|m| n >= m) {
            break; // the caller keeps no more
        }
        if opts.cancel.is_cancelled() {
            return Err(ConnectorError::cancelled().into());
        }
        let mut row = row?;
        let mut values = Vec::with_capacity(types.len());
        for (i, t) in types.iter().enumerate() {
            values.push(native_types::value(*t, whole(row.take_value(i).ok().flatten())?));
        }
        b.push_row(values);
        if b.is_full() && !tx.blocking_send(Ok(StreamEvent::Batch(b.finish()?))) {
            return Ok(());
        }
    }
    if !b.is_empty() && !tx.blocking_send(Ok(StreamEvent::Batch(b.finish()?))) {
        return Ok(());
    }
    for n in b.notices(None) {
        tx.blocking_send(Ok(StreamEvent::Notice(n)));
    }
    tx.blocking_send(Ok(StreamEvent::Done(ExecSummary::default())));
    Ok(())
}

/// A statement that returns no rows: committed when it succeeds and wrote
/// (not on a read-only connection; DDL commits itself).
fn exec(conn: &Connection, mut st: oracledb::Statement, sql: &str, tx: &StreamSender, read_only: bool, state: &mut State) -> std::result::Result<(), Failure> {
    let (is_dml, is_ddl) = (st.is_dml(), st.is_ddl());
    let r = st.execute(&[]).map(|r| r.rows_affected());
    drop(st);
    // Printed before a failure too (what ran up to the error).
    if reads_output(sql)
        && let Some(n) = read_output(conn)
    {
        tx.blocking_send(Ok(StreamEvent::Notice(n)));
    }
    let n = r?;
    // A commit that fails (a Stop's break landing on it) is rolled back:
    // the next statement's commit would keep what was stopped.
    if !read_only
        && !is_ddl
        && let Err(e) = conn.commit()
    {
        let _ = conn.rollback();
        return Err(e.into());
    }
    if is_alter_session(sql) {
        remember(&mut state.setup, sql);
    }
    // DDL, ALTER SESSION (current_schema) or a block may change the
    // columns a query's names stand for.
    if !is_dml {
        state.plain.clear();
    }
    tx.blocking_send(Ok(StreamEvent::Done(ExecSummary { rows_affected: is_dml.then_some(n) })));
    Ok(())
}

// ------------------------------------------------------------ session setup

/// An ALTER SESSION statement that ran, and what it sets.
#[derive(Clone, Debug)]
pub(crate) struct Setup {
    sql: String,
    keys: Vec<String>,
}

/// `sql` past leading comments, in words.
fn words(sql: &str) -> Vec<String> {
    let mut s = sql;
    loop {
        s = s.trim_start();
        if let Some(r) = s.strip_prefix("--") {
            s = r.find('\n').map_or("", |i| &r[i + 1..]);
        } else if let Some(r) = s.strip_prefix("/*") {
            s = r.find("*/").map_or("", |i| &r[i + 2..]);
        } else {
            break;
        }
    }
    s.split_whitespace().map(str::to_string).collect()
}

fn is_alter_session(sql: &str) -> bool {
    let w = words(sql);
    w.len() >= 2 && w[0].eq_ignore_ascii_case("ALTER") && w[1].eq_ignore_ascii_case("SESSION")
}

/// What an ALTER SESSION statement sets, so a later one can take its place:
/// the parameters of SET (`SET a = 1 b = 'x y'`: A, B), the feature of
/// ENABLE/DISABLE/FORCE (`ENABLE PARALLEL DML 4`: PARALLEL DML). Anything
/// else (SET EVENTS, a form not read here) is keyed by its whole text, so
/// only the same statement replaces it.
fn session_keys(sql: &str) -> Vec<String> {
    let w = words(sql);
    let body = w.join(" ");
    let body = body.trim_end_matches([';', ' ']);
    let whole = vec![format!("={}", body.to_uppercase())];
    if w.len() < 3 {
        return whole;
    }
    match w[2].to_uppercase().as_str() {
        "ENABLE" | "DISABLE" | "FORCE" => {
            let rest: Vec<String> = w[3..].iter().map(|x| x.trim_end_matches(';').to_uppercase()).collect();
            if rest.len() >= 2 && rest[0] == "PARALLEL" {
                return vec![format!("PARALLEL {}", rest[1])];
            }
            if rest.is_empty() {
                return whole;
            }
            vec![rest.join(" ")]
        }
        "SET" => set_keys(body).unwrap_or(whole),
        _ => whole,
    }
}

/// The names `SET name = value [name = value …]` sets (values may be quoted).
fn set_keys(body: &str) -> Option<Vec<String>> {
    let b = body.as_bytes();
    let mut i = body.to_uppercase().find("SET")? + 3;
    let mut keys = Vec::new();
    let skip_ws = |i: &mut usize| {
        while *i < b.len() && b[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    loop {
        skip_ws(&mut i);
        if i >= b.len() {
            break;
        }
        let start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'$' | b'#' | b'.')) {
            i += 1;
        }
        if i == start {
            return None;
        }
        let name = body[start..i].to_uppercase();
        skip_ws(&mut i);
        if i >= b.len() || b[i] != b'=' {
            return None; // SET EVENTS '…'
        }
        i += 1;
        skip_ws(&mut i);
        if i < b.len() && (b[i] == b'\'' || b[i] == b'"') {
            let q = b[i];
            i += 1;
            loop {
                if i >= b.len() {
                    return None;
                }
                if b[i] == q {
                    if b.get(i + 1) == Some(&q) {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i += 1;
        } else {
            while i < b.len() && !b[i].is_ascii_whitespace() {
                i += 1;
            }
        }
        keys.push(name);
    }
    (!keys.is_empty()).then_some(keys)
}

/// Keeps `sql` to replay on a new connection, in the order statements last
/// ran; one whose settings later statements all set again is dropped
/// (`current_schema = A`, `= B`, `= A` replays as just A), so the list holds
/// at most one statement per setting.
fn remember(setup: &mut Vec<Setup>, sql: &str) {
    setup.push(Setup { sql: sql.to_string(), keys: session_keys(sql) });
    let mut set = std::collections::HashSet::new();
    let mut keep = vec![false; setup.len()];
    for (i, s) in setup.iter().enumerate().rev() {
        for k in &s.keys {
            if set.insert(k.clone()) {
                keep[i] = true;
            }
        }
    }
    let mut i = 0;
    setup.retain(|_| {
        i += 1;
        keep[i - 1]
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use databrain_auth::AuthMethod;
    use databrain_connector_core::ConnectorKind;

    fn cfg(options: &[(&str, &str)]) -> ConnectionConfig {
        let mut c = ConnectionConfig::new(ConnectorKind::Oracle, AuthMethod::Password { user: "u".into() });
        c.host = Some("db".into());
        for (k, v) in options {
            c.options.insert(k.to_string(), v.to_string());
        }
        c
    }

    /// The host fields, an address or a descriptor go to the driver as
    /// written; anything else is a TNS alias.
    #[test]
    fn sign_in_targets() {
        let t = |o: &[(&str, &str)]| SignIn::new(&cfg(o), "u").target;
        assert_eq!(t(&[("service_name", "ORCLPDB1")]), Target::Address("db:1521/ORCLPDB1".into()));
        let mut v6 = cfg(&[]);
        v6.host = Some("::1".into());
        v6.port = Some(1522);
        assert_eq!(SignIn::new(&v6, "u").target, Target::Address("[::1]:1522/FREEPDB1".into()));
        for cs in ["db:1521/S", "//db/S", "tcps://db:2484/S?wallet_location=/w", "(DESCRIPTION=(ADDRESS=(HOST=db)(PORT=1521)))"] {
            assert_eq!(t(&[("connect_string", cs)]), Target::Address(cs.into()), "{cs}");
        }
        assert_eq!(t(&[("connect_string", " PROD ")]), Target::Alias("PROD".into()));
        let s = SignIn::new(&cfg(&[(databrain_connector_core::CONNECT_TIMEOUT_OPTION, "7")]), "u");
        assert_eq!(s.timeout, Duration::from_secs(7));
        assert_eq!(SignIn::new(&cfg(&[]), "u").timeout, CONNECT_TIMEOUT);
    }

    /// An alias found in none of the folders says where it looked.
    #[test]
    fn a_missing_alias_says_where_it_looked() {
        let s = SignIn::new(&cfg(&[("connect_string", "NO_SUCH_ALIAS_DBR")]), "u");
        let Err(e) = s.config("pw", None) else { panic!("found") };
        assert!(e.message.contains("NO_SUCH_ALIAS_DBR") && e.message.contains("TNS_ADMIN"), "{}", e.message);
    }

    /// The settings replayed after a reconnect: each one's last value, in
    /// the order they last ran.
    #[test]
    fn session_setup_replays_the_last_value() {
        let mut s = Vec::new();
        for q in [
            "alter session set current_schema = A",
            "alter session set nls_date_format = 'YYYY-MM-DD HH24:MI:SS'",
            "ALTER SESSION SET CURRENT_SCHEMA=B",
            "/* again */ alter session set current_schema = A",
            "alter session enable parallel dml",
            "alter session disable parallel dml",
        ] {
            assert!(is_alter_session(q), "{q}");
            remember(&mut s, q);
        }
        let got: Vec<&str> = s.iter().map(|x| x.sql.as_str()).collect();
        assert_eq!(
            got,
            [
                "alter session set nls_date_format = 'YYYY-MM-DD HH24:MI:SS'",
                "/* again */ alter session set current_schema = A",
                "alter session disable parallel dml"
            ]
        );

        // Many settings: none lost, one statement per setting.
        let mut s = Vec::new();
        for i in 0..200 {
            remember(&mut s, &format!("alter session set p{} = {i}", i % 100));
        }
        assert_eq!((s.len(), s[99].sql.as_str()), (100, "alter session set p99 = 199"));

        // A statement setting two keeps its place until both are set again.
        let mut s = Vec::new();
        remember(&mut s, "alter session set a = 1 b = 'x y'");
        remember(&mut s, "alter session set a = 2");
        assert_eq!(s.len(), 2, "b is still set by the first");
        remember(&mut s, "alter session set b = 3");
        assert_eq!((s.len(), s[0].sql.as_str()), (2, "alter session set a = 2"));
        // Forms not read here are kept by their text, in order.
        let mut s = Vec::new();
        remember(&mut s, "alter session set events '10046 trace name context forever'");
        remember(&mut s, "alter session set events '10046 trace name context off'");
        assert_eq!(s.len(), 2);
        assert!(!is_alter_session("select 1 from dual") && !is_alter_session("-- alter session set x = 1\nselect 1 from dual"));
    }

    /// DBMS_OUTPUT's text: lines (empty ones kept), and the note when lines were left.
    #[test]
    fn output_text() {
        assert_eq!(output_lines("0a\n\nb\n").as_deref(), Some("a\n\nb"));
        assert_eq!(output_lines("0"), None);
        assert_eq!(output_lines(""), None);
        assert!(output_lines("1x\n").unwrap().ends_with("… more DBMS_OUTPUT not shown (the first 1 lines are)"));
    }

    /// A sign-in that fails (nothing listening, a bad port, a host that
    /// doesn't resolve, an alias not found, a damaged descriptor) never says
    /// the password, nor the new one.
    #[tokio::test]
    async fn failed_sign_ins_never_say_the_password() {
        use databrain_auth::InlineCredentialSource;
        for pw in ["pw-SECRET", "p@ss:/?#-SECRET", "p\"'()=-SECRET"] {
            for cs in [
                "",
                "(DESCRIPTION=(ADDRESS=(HOST=127.0.0.1)(PORT=1))(CONNECT_DATA=(SERVICE_NAME=S)))",
                "(DESCRIPTION=(ADDRESS=(HOST=127.0.0.1)(PORT=x)))",
                "(bad",
                "127.0.0.1:1/S",
                "127.0.0.1:x/S",
                "nosuchalias",
                "nosuch.invalid:1521/S",
            ] {
                let mut c = cfg(&[("connect_string", cs), (databrain_connector_core::CONNECT_TIMEOUT_OPTION, "3")]);
                c.host = Some("127.0.0.1".into());
                c.port = Some(1);
                let creds = Arc::new(InlineCredentialSource::new(AuthMethod::Password { user: "u".into() }, Some(secrecy::SecretString::from(pw.to_string()))));
                let Err(e) = open(&c, "u", pw.to_string(), creds).await else { panic!("{pw} {cs}: connected") };
                assert!(!e.message.contains("SECRET"), "{pw} {cs}: {}", e.message);
                let Err(e) = change_expired_password(&c, "u", pw, "new-SECRET").await else { panic!("{pw} {cs}: changed") };
                assert!(!e.message.contains("SECRET"), "{pw} {cs}: {}", e.message);
            }
        }
    }

    /// A listener that accepts and never answers fails the connect within
    /// its time limit (upstream #107: it waited forever).
    #[tokio::test]
    async fn a_silent_listener_times_out() {
        use databrain_auth::InlineCredentialSource;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let _keep = std::thread::spawn(move || {
            let conns: Vec<_> = l.incoming().take(2).collect();
            std::thread::sleep(Duration::from_secs(30));
            drop(conns);
        });
        let mut c = cfg(&[(databrain_connector_core::CONNECT_TIMEOUT_OPTION, "1")]);
        c.host = Some("127.0.0.1".into());
        c.port = Some(port);
        let creds = Arc::new(InlineCredentialSource::new(AuthMethod::Password { user: "u".into() }, Some(secrecy::SecretString::from("pw".to_string()))));
        let started = Instant::now();
        let r = tokio::time::timeout(Duration::from_secs(10), open(&c, "u", "pw".into(), creds)).await.expect("the connect waited past its limit");
        let Err(e) = r else { panic!("connected") };
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert_eq!(e.kind, databrain_connector_core::ErrorKind::Connection, "{e:?}");
    }

    /// Reads one TNS CONNECT from `s` and returns its connect data (inline,
    /// or in the DATA packet after it when it is long).
    fn read_connect_data(s: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let mut packet = || {
            let mut head = [0u8; 8];
            s.read_exact(&mut head).unwrap();
            let mut body = vec![0u8; u16::from_be_bytes([head[0], head[1]]) as usize - 8];
            s.read_exact(&mut body).unwrap();
            (head[4], body)
        };
        let (kind, body) = packet();
        assert_eq!(kind, 1, "not a CONNECT");
        let len = u16::from_be_bytes([body[16], body[17]]) as usize;
        let at = u16::from_be_bytes([body[18], body[19]]) as usize - 8;
        if body.len() >= at + len {
            return String::from_utf8_lossy(&body[at..at + len]).into_owned();
        }
        let (kind, data) = packet();
        assert_eq!(kind, 6, "not the CONNECT's DATA");
        String::from_utf8_lossy(&data[2..2 + len]).into_owned()
    }

    /// A TNS packet of `kind` with `body` after the header.
    fn tns_packet(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut p = ((body.len() + 8) as u16).to_be_bytes().to_vec();
        p.extend([0, 0, kind, 0, 0, 0]);
        p.extend(body);
        p
    }

    /// Answers one CONNECT on `l` with a listener redirect to `redirect`.
    fn redirect_once(l: &std::net::TcpListener, redirect: &str) {
        use std::io::Write;
        let (mut s, _) = l.accept().unwrap();
        read_connect_data(&mut s);
        s.write_all(&tns_packet(5, &(redirect.len() as u16).to_be_bytes())).unwrap();
        let mut data = vec![0, 0];
        data.extend(redirect.as_bytes());
        s.write_all(&tns_packet(6, &data)).unwrap();
    }

    /// Signs in to the descriptor's first address with service FIRST, within
    /// 3 s; the error.
    async fn sign_in_error(port: u16) -> ConnectorError {
        use databrain_auth::InlineCredentialSource;
        let cs = format!("(DESCRIPTION=(ADDRESS=(HOST=127.0.0.1)(PORT={port}))(CONNECT_DATA=(SERVICE_NAME=FIRST)))");
        let c = cfg(&[("connect_string", &cs), (databrain_connector_core::CONNECT_TIMEOUT_OPTION, "3")]);
        let creds = Arc::new(InlineCredentialSource::new(AuthMethod::Password { user: "u".into() }, Some(secrecy::SecretString::from("pw".to_string()))));
        let r = tokio::time::timeout(Duration::from_secs(10), open(&c, "u", "pw".into(), creds)).await.expect("the connect hung");
        let Err(e) = r else { panic!("connected") };
        e
    }

    /// A listener redirect is followed when the address comes bare, inside
    /// a DESCRIPTION (a RAC SCAN listener sends that: "invalid redirect"
    /// before, upstream #88), a DESCRIPTION_LIST or an ADDRESS_LIST, or
    /// without connect data after it (the first connect data is sent again),
    /// keeping the connection's protocol.
    /// The second listener refuses with ORA-12514, so the error says which
    /// address was dialed.
    #[tokio::test]
    async fn a_listener_redirect_is_followed() {
        use std::io::Write;
        const NEW: &str = "\0(DESCRIPTION=(CONNECT_DATA=(SERVICE_NAME=REDIRECTED)))";
        type Form = fn(&str) -> String;
        let forms: [(Form, &str); 7] = [
            (|a| format!("{a}{NEW}"), "REDIRECTED"),
            // The protocol stays the connection's (a TCPS one stays TCPS).
            (|a| format!("{}{NEW}", a.replace("PROTOCOL=TCP", "PROTOCOL=TCPS")), "REDIRECTED"),
            (|a| format!("(DESCRIPTION={a}){NEW}"), "REDIRECTED"),
            (|a| format!("(DESCRIPTION_LIST=(DESCRIPTION=(ADDRESS_LIST={a}))){NEW}"), "REDIRECTED"),
            (|a| format!(" (DESCRIPTION=(ADDRESS_LIST=(LOAD_BALANCE=ON){a}(ADDRESS=(HOST=127.0.0.1)(PORT=1)))){NEW}"), "REDIRECTED"),
            (|a| format!("(DESCRIPTION={a})"), "FIRST"),
            (|a| format!("{a}\0"), "FIRST"),
        ];
        for (form, service) in forms {
            let first = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let second = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let (first_port, second_port) = (first.local_addr().unwrap().port(), second.local_addr().unwrap().port());
            let redirect = form(&format!("(ADDRESS=(PROTOCOL=TCP)(HOST=127.0.0.1)(PORT={second_port}))"));
            let shown = redirect.clone();
            std::thread::spawn(move || redirect_once(&first, &redirect));
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let (mut s, _) = second.accept().unwrap();
                tx.send(read_connect_data(&mut s)).unwrap();
                let refuse = b"(DESCRIPTION=(ERR=12514))";
                let mut body = vec![0, 0];
                body.extend((refuse.len() as u16).to_be_bytes());
                body.extend(refuse);
                s.write_all(&tns_packet(4, &body)).unwrap();
            });
            let e = sign_in_error(first_port).await;
            assert!(!e.message.contains("invalid redirect"), "{shown:?}: {}", e.message);
            assert_eq!(e.code.as_deref(), Some("ORA-12514"), "{shown:?}: {e:?}");
            assert!(e.message.contains(&second_port.to_string()), "{shown:?}: {}", e.message);
            let sent = rx.recv_timeout(Duration::from_secs(1)).expect("the redirect wasn't dialed");
            assert!(sent.contains(&format!("SERVICE_NAME={service}")), "{shown:?}: {sent}");
        }
    }

    /// Redirect data with no address in it, an address without a host or
    /// with a bad port, is refused as an invalid redirect, with the data in
    /// the message.
    #[tokio::test]
    async fn a_redirect_without_an_address_is_refused() {
        for redirect in [
            "(DESCRIPTION=(CONNECT_DATA=(SERVICE_NAME=S)))\0x",
            "(ADDRESS=(PORT=1521))\0x",
            "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(PORT=1521)))\0x",
            "(ADDRESS=(HOST=127.0.0.1)(PORT=99999))\0x",
            "nonsense",
        ] {
            let first = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let first_port = first.local_addr().unwrap().port();
            std::thread::spawn(move || redirect_once(&first, redirect));
            let e = sign_in_error(first_port).await;
            let shown = redirect.split('\0').next().unwrap();
            assert!(e.message.contains("invalid redirect") && e.message.contains(shown), "{redirect:?}: {}", e.message);
        }
    }

    /// A listener that keeps redirecting to itself fails the connect after
    /// 10 redirects instead of looping.
    #[tokio::test]
    async fn a_redirect_loop_ends() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let redirect = format!("(ADDRESS=(HOST=127.0.0.1)(PORT={port}))\0(DESCRIPTION=(CONNECT_DATA=(SERVICE_NAME=S)))");
        let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = served.clone();
        std::thread::spawn(move || {
            loop {
                redirect_once(&l, &redirect);
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let e = sign_in_error(port).await;
        assert!(e.message.contains("more than 10 redirects"), "{}", e.message);
        // The 11th is counted once written, which may be after the error.
        let n = served.load(std::sync::atomic::Ordering::SeqCst);
        assert!((10..=11).contains(&n), "{n} redirects");
    }
}
