//! Query orchestration: per-tab sessions, jobs that run scripts statement by
//! statement, row caps, cancellation, write-safety confirmation and history.
//!
//! UI-facing progress is reported through an [`EventSink`] so the engine has
//! no dependency on Tauri.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod combined;
pub mod compare;
mod connect;
mod describe_cache;
pub use describe_cache::DESCRIBE_KEEP;
pub mod edit;
mod error;
mod events;
mod export;
mod guard;
pub mod load;
mod metadata;
pub mod outputs;
pub mod plan;
pub mod probe;
mod pushdown;
pub mod related;
mod run;
mod running;
pub mod schema_diff;
mod server_details;
mod sessions;
pub mod testdata;
pub mod trace;

pub use combined::{OUTER_FAILED, PART_ROWS_DEFAULT, PART_ROWS_SETTING, PART_TOO_LARGE, PUSHDOWN_SETTING};
pub use error::*;
pub use events::*;
use guard::{Guarded, Hold, Intent};
pub use load::{LoadCheck, LoadDryRun, LoadEvent, LoadObserver, LoadReport, LoadRows, LoadSpec, LoadTarget, NoLoadObserver};
pub use metadata::DefaultNamespace;
pub use outputs::{NewOutput, OutputInfo, OutputRegistry, OutputState, OutputTables};
pub use run::{RowTap, TappedBatch, TimeLimit, may_change_data};
pub use running::{PUBLISH_EVERY, STOPPED};
pub use server_details::ServerDetailsRequest;
pub use trace::{QueryTrace, StopBy};

use databrain_auth::{
    AuthStatus, CredentialSource, ExposeSecret, InlineCredentialSource, Interaction, NonInteractive, SecretRef, SecretStore, credential_source,
};
use databrain_connector_core::sql::{Checked, Classification, Statement, StatementKind, split_statements};
use databrain_connector_core::{
    CancellationToken, ConnectionConfig, ConnectorError, ConnectorRegistry, DbObject, ErrorKind, ExecOptions, ObjectDetail, SchemaInfo, Session, StreamEvent,
    TableLayout,
};
use databrain_result_store::{ResultInfo, ResultStore};
use databrain_ssh_tunnel::{SshSecret, Tunnel, TunnelSpec};
use databrain_workspace::{ConnectionProfile, EnvTag, NewHistory, Origin, RunStatus, SessionRole, Workspace, now_ms};
use parking_lot::Mutex;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

// ------------------------------------------------------------------ requests

#[derive(Debug, Clone, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct RunRequest {
    pub connection_id: String,
    pub tab_id: String,
    /// Full editor text or selection to run.
    pub sql: String,
    /// Offset of `sql` within the editor document (for error locations).
    #[serde(default)]
    pub base_offset: usize,
    /// Max rows kept per result; `None` or 0 = unlimited.
    #[serde(default)]
    pub row_limit: Option<usize>,
    /// Set after the user confirmed a write-safety prompt.
    #[serde(default)]
    pub confirmed: bool,
    /// Who submitted the query (recorded in history).
    #[serde(default)]
    #[ts(as = "Option<Origin>", optional)]
    pub origin: Origin,
    /// Share one database session between several run keys (notebook
    /// cells: each cell keeps its own results, all cells share temp tables
    /// and session settings). Defaults to `tab_id`.
    #[serde(default)]
    pub session_key: Option<String>,
    /// Name the job's last result (`results.<name>` in DuckDB sessions).
    #[serde(default)]
    pub output_name: Option<String>,
    /// Values of `:name` parameters in `sql` (editor parameter boxes).
    #[serde(default)]
    pub params: HashMap<String, databrain_connector_core::sql::ParamValue>,
    /// Output columns the statement must not see (the assistant's runs that
    /// read `results.<name>`); not sent by the UI.
    #[serde(skip)]
    #[ts(skip)]
    pub output_masks: Option<std::sync::Arc<databrain_connector_core::external::OutputMasks>>,
    /// Rows a part of a combined query may have (0: no limit); `None`: the
    /// setting ([`PART_ROWS_SETTING`]). "Run again without the limit" sends 0.
    #[serde(default)]
    pub part_rows: Option<usize>,
    /// Push the outer query's columns, filters and limit into the parts;
    /// `None`: the setting ([`PUSHDOWN_SETTING`], on by default).
    #[serde(default)]
    pub pushdown: Option<bool>,
    /// Run only this part (its CTE name) of the one combined statement in
    /// `sql`, alone on its connection ("Run this part"): its rows are the
    /// statement's result, read whole up to the part cap, without pushdown.
    #[serde(default)]
    pub only_part: Option<String>,
    /// "Run the join only": a part whose rows this tab already read, and
    /// that its database can't have changed since (as far as DataBrain
    /// knows), is reused instead of read again
    /// (`OutputRegistry::claim_part_output`); the others run.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub reuse_parts: bool,
    /// The assistant's combined query (docs/design/combined-phase4.md §2,
    /// and an MCP client's, §3): the connections its parts may be on and
    /// the masks of each part's rows. Without it the assistant's and MCP's
    /// runs refuse parts. Only in-process callers set it, never the UI.
    #[serde(skip)]
    #[ts(skip)]
    pub ai_parts: Option<std::sync::Arc<AiParts>>,
    /// The assistant's (or MCP client's) trace step that runs it: kept with
    /// its history rows. Only in-process callers set it, never the UI.
    #[serde(skip)]
    #[ts(skip)]
    pub ai_step: Option<i64>,
}

/// What the assistant's combined query may use: parts only on these
/// connections, named by id (`@id:…`), and, once each part's rows are an
/// output, the columns of it the outer query must see masked.
pub struct AiParts {
    /// Connection ids a part may name.
    pub scope: Vec<String>,
    /// The masked columns of a part's output (an empty list: none). An
    /// error, or a panic, stops the statement before the outer query reads
    /// any part.
    #[allow(clippy::type_complexity)]
    pub masks: Box<dyn Fn(&OutputInfo) -> std::result::Result<Vec<String>, String> + Send + Sync>,
}

impl std::fmt::Debug for AiParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiParts").field("scope", &self.scope).finish_non_exhaustive()
    }
}

impl RunRequest {
    /// The connections the assistant's parts may name ([`AiParts::scope`]).
    pub(crate) fn ai_scope(&self) -> Option<&[String]> {
        self.ai_parts.as_deref().map(|a| a.scope.as_slice())
    }

    pub fn session_key(&self) -> &str {
        self.session_key.as_deref().filter(|k| !k.is_empty()).unwrap_or(&self.tab_id)
    }
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct PlannedStatement {
    pub index: usize,
    pub start: usize,
    pub end: usize,
    /// Its text (parameters bound) and classification: what runs is what
    /// the safety checks read.
    #[serde(flatten)]
    #[ts(flatten)]
    pub checked: Checked,
    /// A combined query: its parts and outer query run elsewhere
    /// ([`QueryEngine::run_combined`]).
    #[serde(skip)]
    #[ts(skip)]
    pub(crate) combined: bool,
}

impl PlannedStatement {
    pub fn sql(&self) -> &str {
        self.checked.sql()
    }

    pub fn classification(&self) -> &Classification {
        self.checked.classification()
    }
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RunResponse {
    Started {
        job_id: String,
        statements: Vec<PlannedStatement>,
    },
    /// Nothing ran; the UI must ask the user and resubmit with `confirmed`.
    NeedsConfirmation {
        reasons: Vec<String>,
        statements: Vec<PlannedStatement>,
    },
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct TestResult {
    pub server_version: String,
    #[ts(as = "f64")]
    pub latency_ms: u64,
}

// ------------------------------------------------------------------ engine

/// Run blocking work (file and workspace writes) from async code without
/// stalling the other tasks of a worker thread: on a multi-thread runtime
/// the thread is handed over while `f` runs; elsewhere `f` just runs.
/// Every runtime DataBrain runs on is multi-thread (the app's, Tauri's;
/// the MCP server's and the jobs runner's, `cli::runtime` in the app
/// crate); a current-thread one is only a test's (`#[tokio::test]`).
pub(crate) fn blocking<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

struct JobHandle {
    /// The connection it runs on (`disconnect` stops it).
    connection_id: String,
    tab_id: String,
    session_key: String,
    cancel: CancellationToken,
    /// Its tab was closed while it ran: outputs it still adds are freed
    /// when it ends.
    tab_closed: bool,
    /// A run's (not an edit's, plan's or export's claim): what the list of
    /// running queries shows ([`QueryEngine::running`]).
    run: Option<running::RunInfo>,
}

/// Gets one run's outcome events (see [`QueryEngine::run_and_wait`]).
type Waiter = tokio::sync::mpsc::UnboundedSender<JobEvent>;

type SessionKey = (String, String); // (connection_id, tab_id)

/// Which catalog session a call takes: the user's (what someone waits for:
/// Show DDL, Columns, completion, a click in the explorer) or the
/// background's (the explorer's checks, refreshes and listings ahead of
/// time), so the second never holds up the first ([`SessionRole::Scan`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lane {
    #[default]
    User,
    Background,
}

/// The explorer's catalog session ([`SessionRole::Meta`]).
fn meta_tab() -> String {
    SessionRole::Meta.key()
}
/// Connection option marking the "Results (DuckDB)" connection.
pub const RESULTS_MARKER: &str = "databrain_results";

const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);

/// A live session plus the SSH tunnel it runs through (kept alive together).
struct Live {
    session: Arc<dyn Session>,
    _tunnel: Option<Arc<Tunnel>>,
    /// Opened for SQL from the AI or MCP in a sandbox (DuckDB).
    sandboxed: bool,
    /// Last time a statement or catalog call used it.
    last_used: parking_lot::Mutex<Instant>,
    /// The session's id on the server, once read ([`QueryEngine::server_session_id`]).
    server_id: parking_lot::Mutex<Option<String>>,
}

/// Setting: close sessions unused for this many minutes (0 = never).
pub const IDLE_DISCONNECT_SETTING: &str = "idle_disconnect_minutes";
/// Default for [`IDLE_DISCONNECT_SETTING`].
pub const IDLE_DISCONNECT_DEFAULT_MINUTES: u64 = 60;

pub struct QueryEngine {
    registry: ConnectorRegistry,
    workspace: Arc<Workspace>,
    secrets: Arc<dyn SecretStore>,
    results: Arc<ResultStore>,
    events: Arc<dyn EventSink>,
    interaction: Mutex<Arc<dyn Interaction>>,
    /// Credential sources per connection (token caches live here).
    creds: Mutex<HashMap<String, Arc<dyn CredentialSource>>>,
    sessions: Mutex<HashMap<SessionKey, Live>>,
    /// Serializes connection attempts per key so parallel calls share one session.
    connecting: Mutex<HashMap<SessionKey, Arc<tokio::sync::Mutex<()>>>>,
    jobs: Mutex<HashMap<String, JobHandle>>,
    /// Traces are kept (see [`QueryEngine::traced`]; a combined query's parts follow it).
    trace_on: std::sync::atomic::AtomicBool,
    /// When `trace_on` was last read from the workspace.
    trace_read: Mutex<Option<Instant>>,
    /// A statement's phases are said live once it has run this long (ms):
    /// a quick one sends nothing more than its trace.
    live_after_ms: std::sync::atomic::AtomicU64,
    /// Sessions' server ids read (tests count them).
    #[cfg(test)]
    session_id_reads: std::sync::atomic::AtomicUsize,
    /// Running connection tests (Test button), cancellable by id.
    tests: Mutex<HashMap<String, CancellationToken>>,
    /// Running full exports (query re-run straight to a file), by id.
    exports: Mutex<HashMap<String, CancellationToken>>,
    /// Rows of the statements run for a tab, handed on as they are read
    /// (`dbr --csv` prints them while the query runs): [`QueryEngine::tap_rows`].
    taps: Mutex<HashMap<String, tokio::sync::mpsc::Sender<TappedBatch>>>,
    /// Files written by finished full exports, by id.
    /// Files of the latest exports (export id, path), newest last, at most
    /// [`export::KEPT_EXPORTS`].
    exported: Mutex<std::collections::VecDeque<(String, std::path::PathBuf)>>,
    outputs: Arc<OutputRegistry>,
    /// Session keys (tabs) in manual-commit mode: writes open a transaction
    /// the user ends with Commit or Rollback.
    manual_commit: Mutex<std::collections::HashSet<String>>,
    /// Table descriptions in progress or recent ([`describe_cache`]).
    describes: describe_cache::DescribeCache,
    /// Connections a write mark couldn't be saved for (the workspace
    /// file busy or failing): none of their parts is reused while the
    /// engine lives ([`QueryEngine::write_seq`]).
    unmarked: Mutex<std::collections::HashSet<String>>,
    /// This process's runs as published for the others ([`running`]).
    publisher: running::Publisher,
}

impl QueryEngine {
    pub fn new(
        registry: ConnectorRegistry,
        workspace: Arc<Workspace>,
        secrets: Arc<dyn SecretStore>,
        results: Arc<ResultStore>,
        events: Arc<dyn EventSink>,
    ) -> Arc<Self> {
        Arc::new(Self {
            registry,
            workspace: workspace.clone(),
            secrets,
            events,
            interaction: Mutex::new(Arc::new(NonInteractive)),
            creds: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            connecting: Mutex::new(HashMap::new()),
            jobs: Mutex::new(HashMap::new()),
            trace_on: std::sync::atomic::AtomicBool::new(true),
            live_after_ms: std::sync::atomic::AtomicU64::new(crate::trace::LIVE_AFTER.as_millis() as u64),
            trace_read: Mutex::new(None),
            #[cfg(test)]
            session_id_reads: Default::default(),
            tests: Mutex::new(HashMap::new()),
            exports: Mutex::new(HashMap::new()),
            taps: Mutex::new(HashMap::new()),
            exported: Mutex::new(std::collections::VecDeque::new()),
            outputs: OutputRegistry::new(results.clone(), workspace.clone()),
            manual_commit: Mutex::new(Default::default()),
            describes: Default::default(),
            unmarked: Mutex::new(Default::default()),
            publisher: Default::default(),
            results,
        })
    }

    pub fn registry(&self) -> &ConnectorRegistry {
        &self.registry
    }

    pub fn workspace(&self) -> &Arc<Workspace> {
        &self.workspace
    }

    pub fn secrets(&self) -> &Arc<dyn SecretStore> {
        &self.secrets
    }

    pub fn outputs(&self) -> &Arc<OutputRegistry> {
        &self.outputs
    }

    /// For DuckDB sessions (`results.<name>`).
    pub fn external_tables(&self) -> Arc<dyn databrain_connector_core::external::ExternalTables> {
        Arc::new(OutputTables(self.outputs.clone()))
    }

    /// The local DuckDB connection used to query outputs together
    /// (`results.<name>`), created on first use. Marked with the option
    /// `databrain_results = 1`.
    pub fn results_connection(&self) -> Result<ConnectionProfile> {
        let existing = self
            .workspace
            .list_connections()?
            .into_iter()
            .find(|c| c.config.kind == databrain_connector_core::ConnectorKind::Duckdb && c.config.opt(RESULTS_MARKER) == Some("1"));
        if let Some(c) = existing {
            return Ok(c);
        }
        let mut config = ConnectionConfig::new(databrain_connector_core::ConnectorKind::Duckdb, databrain_auth::AuthMethod::None);
        config.options.insert(RESULTS_MARKER.into(), "1".into());
        Ok(self.workspace.save_connection(ConnectionProfile {
            id: String::new(),
            name: "Results (DuckDB)".into(),
            config,
            color: Some("#a78bfa".into()),
            env: EnvTag::None,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        })?)
    }

    pub fn outputs_changed(&self) {
        self.events.emit(JobEvent::OutputsChanged { job_id: String::new(), tab_id: String::new() });
    }

    pub fn results(&self) -> &Arc<ResultStore> {
        &self.results
    }
}

struct StatementOutcome {
    result: Option<ResultInfo>,
    rows_affected: Option<u64>,
    notices: Vec<String>,
    server_ms: Option<u64>,
    /// What ran when it isn't the statement's own text (a combined query:
    /// its outer query over the parts' outputs), for its output.
    ran_sql: Option<String>,
    /// One part of a combined statement run alone ("Run this part"): its
    /// output is that part's connection's.
    part_of: Option<PartOf>,
}

/// Where a part run alone ran (see [`RunRequest::only_part`]).
#[derive(Clone)]
struct PartOf {
    name: String,
    connection_id: String,
    connection_name: String,
    kind: databrain_connector_core::ConnectorKind,
    /// The connection's write count before it read ([`OutputInfo::write_seq`]).
    write_seq: Option<i64>,
}

#[cfg(test)]
mod tests;
