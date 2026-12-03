//! `databrain mcp`'s end: when the client closes its input, the server's
//! queries are stopped and leave the app's Running now, and the results it
//! kept on disk are deleted (`cli::mcp::serve_until_closed`).

use std::sync::Arc;
use std::time::Duration;

use databrain_ai::mcp::McpServer;
use databrain_app::api::{self, AppState, SaveConnectionArgs};
use databrain_auth::{AuthMethod, MemoryStore};
use databrain_connector_core::{ConnectionConfig, ConnectorKind};
use databrain_query_engine::{EventSink, JobEvent};
use databrain_workspace::{AiPolicy, ConnectionProfile, EnvTag, Origin, RunQueryPolicy, Workspace};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Quiet;
impl EventSink for Quiet {
    fn emit(&self, _: JobEvent) {}
}

struct NoUi;
impl databrain_app::ai_api::UiBridge for NoUi {
    fn emit(&self, _: &str, _: Value) {}
    fn open_url(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Never ends on its own.
const SLOW: &str = "with recursive c(x) as (select 1 union all select x+1 from c) select count(*) from c";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mcp_server_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(Arc::new(Workspace::open_in_memory().unwrap()), Arc::new(MemoryStore::default()), Arc::new(Quiet), Arc::new(NoUi));
    // As `serve` sets it up: published as the MCP server's, spilling under its folder.
    st.engine.set_owner_kind("mcp");
    st.engine.set_publish_interval(Duration::from_millis(50));
    api::set_results_spill(&st.engine, dir.path());
    let spill = st.engine.results().spill_root().expect("a spill folder of its own");
    assert!(spill.exists(), "{}", spill.display());

    let db = dir.path().join("shop.db");
    let mut cfg = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    cfg.file_path = Some(db.to_string_lossy().into_owned());
    let profile = ConnectionProfile {
        id: String::new(),
        name: "Shop".into(),
        config: cfg,
        color: None,
        env: EnvTag::Dev,
        folder_id: None,
        has_secret: false,
        ai_policy: AiPolicy { mcp_enabled: true, run_query: RunQueryPolicy::AutoRead, ..Default::default() },
        created_at: 0,
        updated_at: 0,
    };
    api::save_connection(&st, SaveConnectionArgs { profile, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap();

    let server = McpServer::new(st.engine.clone(), st.hub.clone());
    let (client, server_io) = tokio::io::duplex(1 << 16);
    let (server_r, server_w) = tokio::io::split(server_io);
    let serving = tokio::spawn(async move { databrain_app::cli::mcp::serve_until_closed(&server, BufReader::new(server_r), server_w).await });
    let (client_r, mut client_w) = tokio::io::split(client);
    let mut lines = BufReader::new(client_r).lines();
    let send = |v: Value| format!("{v}\n");
    client_w
        .write_all(send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}})).as_bytes())
        .await
        .unwrap();
    let init: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(init["id"], 1);
    client_w
        .write_all(
            send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "Shop", "sql": SLOW}}}))
                .as_bytes(),
        )
        .await
        .unwrap();

    // The query runs, listed where the app reads other processes' runs.
    let listed = || st.workspace.running_others("someone else", databrain_workspace::now_ms()).unwrap();
    for _ in 0..500 {
        if !listed().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let runs = listed();
    assert!(runs.len() == 1 && runs[0].origin == Origin::Mcp, "{runs:?}");

    // The client leaves: the server stops its query and ends.
    client_w.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), serving).await.expect("the server ends").unwrap().unwrap();
    assert!(listed().is_empty(), "nothing left in Running now: {:?}", listed());
    assert!(st.engine.running().is_empty());
    assert!(!spill.exists(), "the spill folder is deleted");
    assert!(st.engine.results().spill_root().is_none());
}

/// The MCP server, its own process on the app's workspace file, stops its
/// client's query at the time limit the app saved (read for each query, so
/// a change made in the app while it runs applies to the next one): the
/// client gets a tool error saying what to do, the query leaves Running now,
/// and its one running query is free for the next call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mcp_server_stops_a_query_at_the_time_limit_saved_by_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace.db");
    let app_ws = Arc::new(Workspace::open(&path).unwrap());
    let app = AppState::new(app_ws.clone(), Arc::new(MemoryStore::default()), Arc::new(Quiet), Arc::new(NoUi));
    let db = dir.path().join("shop.db");
    let mut cfg = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    cfg.file_path = Some(db.to_string_lossy().into_owned());
    let profile = ConnectionProfile {
        id: String::new(),
        name: "Shop".into(),
        config: cfg,
        color: None,
        env: EnvTag::Dev,
        folder_id: None,
        has_secret: false,
        ai_policy: AiPolicy { mcp_enabled: true, run_query: RunQueryPolicy::AutoRead, ..Default::default() },
        created_at: 0,
        updated_at: 0,
    };
    api::save_connection(&app, SaveConnectionArgs { profile, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap();
    // Saved in the app's Settings, as its UI saves it.
    api::set_setting(&app, databrain_workspace::AI_QUERY_TIME_LIMIT_SETTING, json!(0.2)).unwrap();

    // The MCP server's own engine on the same file, as `databrain mcp` opens it.
    let mcp_ws = Arc::new(Workspace::open(&path).unwrap());
    let (engine, hub) = databrain_app::cli::mcp::engine(&path, mcp_ws);
    let server = McpServer::new(engine.clone(), hub);
    let call = |id: u64, sql: &str| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "Shop", "sql": sql}}});
    let text = |r: &Value| r["result"]["content"][0]["text"].as_str().unwrap_or_default().to_string();

    let r = server.handle(&call(1, SLOW)).await.unwrap();
    assert_eq!(r["result"]["isError"], json!(true), "{r}");
    assert!(text(&r).starts_with("ERROR: Stopped after 200 ms (the query time limit"), "{r}");
    assert!(engine.running().is_empty(), "{:?}", engine.running());
    let h = app_ws.list_history(&Default::default()).unwrap();
    assert!(h[0].origin == Origin::Mcp && h[0].error.as_deref().is_some_and(|e| e.starts_with("Stopped after 200 ms")), "{:?}", h[0]);

    // Free for the next query.
    let r = server.handle(&call(2, "select 1 as x")).await.unwrap();
    assert_eq!(r["result"]["isError"], json!(false), "{r}");
    assert!(text(&r).contains("returned 1 rows"), "{r}");

    // Changed in the app meanwhile: the next query follows it.
    api::set_setting(&app, databrain_workspace::AI_QUERY_TIME_LIMIT_SETTING, json!(0.4)).unwrap();
    let r = server.handle(&call(3, SLOW)).await.unwrap();
    assert!(text(&r).starts_with("ERROR: Stopped after 400 ms"), "{r}");
    assert!(engine.running().is_empty());
}

/// An MCP server process keeps one trace for all its calls: opened when the
/// client says who it is, each call a step with its rule, ended when the
/// client closes it; the app reads it from the workspace. A killed process
/// leaves its trace open (and every call in the audit).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_mcp_process_keeps_one_trace_the_app_reads() {
    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(Arc::new(Workspace::open_in_memory().unwrap()), Arc::new(MemoryStore::default()), Arc::new(Quiet), Arc::new(NoUi));
    let mut cfg = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    cfg.file_path = Some(dir.path().join("shop.db").to_string_lossy().into_owned());
    let profile = ConnectionProfile {
        id: String::new(),
        name: "Shop".into(),
        config: cfg,
        color: None,
        env: EnvTag::Dev,
        folder_id: None,
        has_secret: false,
        ai_policy: AiPolicy { mcp_enabled: true, run_query: RunQueryPolicy::AutoRead, ..Default::default() },
        created_at: 0,
        updated_at: 0,
    };
    let shop = api::save_connection(&st, SaveConnectionArgs { profile, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap();
    let session = |end: bool| {
        let (engine, hub) = (st.engine.clone(), st.hub.clone());
        async move {
            let (client, server_io) = tokio::io::duplex(1 << 16);
            let (r, w) = tokio::io::split(server_io);
            let serving = tokio::spawn(async move {
                if end {
                    databrain_app::cli::mcp::serve_on(engine, hub, BufReader::new(r), w).await
                } else {
                    // Killed: served, but its end never runs.
                    let server = McpServer::new(engine, hub);
                    let out = databrain_app::cli::mcp::serve_until_closed(&server, BufReader::new(r), w).await;
                    std::mem::forget(server);
                    out
                }
            });
            let (cr, mut cw) = tokio::io::split(client);
            let mut lines = BufReader::new(cr).lines();
            for m in [
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "Claude Code", "version": "2.1"}}}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "list_connections", "arguments": {}}}),
                json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "Shop", "sql": "select 1 as one"}}}),
            ] {
                cw.write_all(format!("{m}\n").as_bytes()).await.unwrap();
                lines.next_line().await.unwrap().expect("an answer");
            }
            cw.shutdown().await.unwrap();
            tokio::time::timeout(Duration::from_secs(30), serving).await.expect("the server ends").unwrap().unwrap();
        }
    };
    session(true).await;
    let ws = &st.workspace;
    let traces = ws.ai_mcp_traces(10).unwrap();
    assert_eq!(traces.len(), 1);
    let t = &traces[0];
    assert_eq!((t.caller.as_str(), t.client.as_deref(), t.status.as_deref()), ("mcp", Some("Claude Code 2.1"), Some("done")));
    assert!(t.owner.starts_with("mcp:"), "{}", t.owner);
    let steps = ws.ai_trace_steps(&t.id, None, 200).unwrap();
    let tools: Vec<_> = steps.iter().filter(|s| s.kind == "tool").map(|s| s.tool.clone().unwrap()).collect();
    assert_eq!(tools, ["list_connections", "run_query"]);
    let rq = steps.iter().find(|s| s.tool.as_deref() == Some("run_query")).unwrap();
    assert_eq!((rq.rule.clone(), rq.connection_id.as_deref()), (Some(json!([{"code": "auto_read"}])), Some(shop.id.as_str())));
    assert_eq!(ws.history_of_ai_step(rq.id).unwrap().len(), 1, "the query names its step");
    assert_eq!(steps.last().unwrap().kind, "end");

    // Killed (its end never ran): the trace stays open; every call is in the audit.
    session(false).await;
    let traces = ws.ai_mcp_traces(10).unwrap();
    assert_eq!(traces.len(), 2);
    assert_eq!((traces[0].status.as_deref(), traces[0].ended_at), (None, None));
    assert_eq!(ws.list_audit(50).unwrap().iter().filter(|a| a.tool == "run_query").count(), 4, "allowed and executed, twice");
}
