//! Each process that runs queries publishes them under its own name: what
//! `dbr`, the background job runner and the MCP server run is listed in the
//! app's Running now as `cli:…`, `jobs:…` and `mcp:…`, can be stopped from
//! there, and is gone from the list once the process ends.

use std::sync::Arc;
use std::time::Duration;

use databrain_app::api::{self, AppState, SaveConnectionArgs};
use databrain_auth::{AuthMethod, MemoryStore};
use databrain_connector_core::{ConnectionConfig, ConnectorKind};
use databrain_query_engine::{EventSink, JobEvent};
use databrain_workspace::{
    AiPolicy, ConnectionProfile, EnvTag, FileFormat, Job, JobNode, JobNodeKind, JobSchedule, LoadMode, RunQueryPolicy, RunningQuery, Workspace, now_ms,
};
use tokio::io::AsyncWriteExt;

/// Runs until it is stopped.
const SLOW: &str = "with recursive c(x) as (select 1 union all select x+1 from c) select count(*) from c";
const STOP: &str = "Stopped by the user in DataBrain (History)";

struct Quiet;
impl EventSink for Quiet {
    fn emit(&self, _: JobEvent) {}
}

struct NoUi;
impl databrain_app::ai_api::UiBridge for NoUi {
    fn emit(&self, _: &str, _: serde_json::Value) {}
    fn open_url(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

/// A process's state on the workspace file in `dir`, publishing every 20 ms.
fn state(dir: &std::path::Path) -> AppState {
    let ws = Arc::new(Workspace::open(dir.join("workspace.db")).unwrap());
    let st = AppState::new(ws, Arc::new(MemoryStore::default()), Arc::new(Quiet), Arc::new(NoUi));
    st.engine.set_publish_interval(Duration::from_millis(20));
    st
}

fn sqlite(st: &AppState, dir: &std::path::Path, ai_policy: AiPolicy) -> String {
    let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    c.file_path = Some(dir.join("data.db").to_string_lossy().into_owned());
    let profile = ConnectionProfile {
        id: String::new(),
        name: "Local".into(),
        config: c,
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: false,
        ai_policy,
        created_at: 0,
        updated_at: 0,
    };
    api::save_connection(st, SaveConnectionArgs { profile, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap().id
}

/// What the app (another process, on the same workspace) lists as running.
fn listed(ws: &Workspace) -> Vec<RunningQuery> {
    ws.running_others("app:0:test", now_ms()).unwrap()
}

/// Until a run is listed: it is `kind`'s; then the app stops it.
async fn listed_then_stopped(ws: &Workspace, kind: &str) {
    let mut rows = Vec::new();
    for _ in 0..1500 {
        rows = listed(ws);
        if !rows.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(rows.len(), 1, "the run is listed: {rows:?}");
    assert!(rows[0].owner.starts_with(&format!("{kind}:")), "listed as {kind}'s: {}", rows[0].owner);
    assert!(ws.running_ask_stop(&rows[0].id, STOP, now_ms()).unwrap());
}

/// Every test ends in time: a hang fails it instead of the whole test run.
async fn guarded(test: impl std::future::Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(120), test).await.expect("the test hung");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dbr_lists_its_runs_as_the_terminals() {
    guarded(async {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        sqlite(&st, dir.path(), AiPolicy::default());
        let args: Vec<String> = ["-c", "Local", "-i", SLOW].iter().map(|s| s.to_string()).collect();
        let opts = databrain_app::cli::query::parse(&args, |p| p.is_file()).unwrap();
        let ws = st.workspace.clone();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let ask = |_: &str| databrain_app::cli::query::Answer::NoTerminal;
        let io = databrain_app::cli::query::Io { out: &mut out, err: &mut err, ask: &ask, cancel: Default::default() };
        let terminal = databrain_app::cli::query::Terminal { out: false, width: 120 };
        let (code, ()) = tokio::join!(databrain_app::cli::query::run_in(&st, opts, io, terminal), listed_then_stopped(&ws, "cli"));
        assert_ne!(code, 0, "stopped");
        assert!(String::from_utf8_lossy(&err).contains(STOP), "{}", String::from_utf8_lossy(&err));
        assert!(listed(&ws).is_empty(), "gone with the process");
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_job_runner_lists_its_runs_as_its_own() {
    guarded(async {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let conn = sqlite(&st, dir.path(), AiPolicy::default());
        let node = JobNode {
            id: "a".into(),
            name: "count".into(),
            kind: JobNodeKind::Query,
            connection_id: Some(conn),
            sql: SLOW.into(),
            x: 0.0,
            y: 0.0,
            target_connection_id: None,
            target_table: None,
            load_mode: LoadMode::Append,
            load_before_sql: None,
            load_after_sql: None,
            key_columns: vec![],
            create_table: true,
            batch_rows: None,
            batch_kb: None,
            load_insert_only: false,
            load_empty_clears: false,
            export_folder: None,
            export_file: None,
            export_format: FileFormat::Csv,
            ai_sql: false,
            limits: Default::default(),
            incremental_column: None,
            incremental_start: None,
            last_run: None,
        };
        st.workspace
            .save_job(Job {
                id: String::new(),
                name: "Slow".into(),
                nodes: vec![node],
                edges: vec![],
                schedule: JobSchedule::default(),
                last_scheduled_at: None,
                params: Default::default(),
                param_set: None,
                limits: Default::default(),
                created_at: 0,
                updated_at: 0,
            })
            .unwrap();
        let ws = st.workspace.clone();
        let args: Vec<String> = ["run", "Slow"].iter().map(|s| s.to_string()).collect();
        let (code, ()) = tokio::join!(databrain_app::cli::jobs::command_in(&st, "run", &args), listed_then_stopped(&ws, "jobs"));
        assert_ne!(code, std::process::ExitCode::SUCCESS, "stopped");
        assert!(listed(&ws).is_empty(), "gone with the process");
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mcp_server_lists_its_runs_as_its_own() {
    guarded(async {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        sqlite(&st, dir.path(), AiPolicy { mcp_enabled: true, run_query: RunQueryPolicy::AutoRead, ..Default::default() });
        let path = dir.path().join("workspace.db");
        let (engine, hub) = databrain_app::cli::mcp::engine(&path, Arc::new(Workspace::open(&path).unwrap()));
        engine.set_publish_interval(Duration::from_millis(20));
        let (mut client, server) = tokio::io::duplex(1 << 16);
        let (from_client, to_client) = tokio::io::split(server);
        let serve = databrain_app::cli::mcp::serve_on(engine, hub, tokio::io::BufReader::new(from_client), to_client);
        let ws = st.workspace.clone();
        let talk = async {
            let calls = [
                serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}),
                serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "Local", "sql": SLOW}}}),
            ];
            for c in calls {
                client.write_all(format!("{c}\n").as_bytes()).await.unwrap();
            }
            listed_then_stopped(&ws, "mcp").await;
            // The client goes: the server ends once the stopped call has answered.
            client.shutdown().await.unwrap();
            let mut answers = String::new();
            tokio::io::AsyncReadExt::read_to_string(&mut client, &mut answers).await.unwrap();
            answers
        };
        let (served, answers) = tokio::join!(serve, talk);
        served.unwrap();
        assert!(answers.contains(STOP), "{answers}");
        assert!(listed(&ws).is_empty(), "gone with the process");
    })
    .await
}
