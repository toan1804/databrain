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

    let server = McpServer { engine: st.engine.clone(), hub: st.hub.clone() };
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
