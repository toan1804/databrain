//! `databrain mcp` (also started as `databrain-mcp`): MCP stdio server exposing DataBrain connections that have
//! "Allow external agents (MCP)" enabled. Configure it in Kiro CLI / Claude
//! Code as a stdio server; it reads the same workspace and keychain as the app.

use std::process::ExitCode;
use std::sync::Arc;

use databrain_ai::mcp::McpServer;
use databrain_auth::SwitchableStore;
use databrain_query_engine::{EventHub, EventSink, JobEvent, QueryEngine};
use databrain_result_store::ResultStore;
use databrain_workspace::Workspace;

struct Quiet;
impl EventSink for Quiet {
    fn emit(&self, _: JobEvent) {}
}

fn workspace_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("DATABRAIN_WORKSPACE") {
        return p.into();
    }
    dirs::data_dir().unwrap_or_else(|| ".".into()).join("dev.databrain.app").join("workspace.db")
}

/// The server's engine on the workspace at `path`: the app's passwords,
/// pinned outputs and drivers, the Instant Client folder followed as the app
/// changes it (read before each load).
pub fn engine(path: &std::path::Path, ws: Arc<Workspace>) -> (Arc<QueryEngine>, Arc<EventHub>) {
    let hub = EventHub::new(Arc::new(Quiet));
    let slot = databrain_connector_core::external::ExternalTablesSlot::new();
    // Same credential store as the app (keychain or the local vault).
    let dir = path.parent().unwrap_or(std::path::Path::new(""));
    let secrets = Arc::new(SwitchableStore::new(crate::api::saved_store_kind(&ws), dir));
    let engine = QueryEngine::new(crate::api::registry_with_outputs(Some(slot.clone())), ws.clone(), secrets, Arc::new(ResultStore::new()), hub.clone());
    slot.set(engine.external_tables());
    // Pinned outputs saved by the app are readable (read-only use) here too.
    engine.outputs().set_snapshot_dir(dir.join("outputs"));
    crate::api::setup_drivers(&engine, &ws, dir, crate::api::OracleClientSetting::Follow);
    (engine, hub)
}

/// Serve MCP on `reader`/`writer` until the client closes it, as the MCP
/// server's process: listed in the app (History → Running now) as the MCP
/// server's, and stoppable from there, until it ends.
pub async fn serve_on<R, W>(engine: Arc<QueryEngine>, hub: Arc<EventHub>, reader: R, writer: W) -> std::io::Result<()>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    engine.set_owner_kind("mcp");
    let server = McpServer::new(engine, hub);
    let r = serve_until_closed(&server, reader, writer).await;
    // The client closed it (or the connection failed): its trace ends. A
    // killed process leaves it open; its audit stays.
    server.end_trace(if r.is_ok() { "done" } else { "failed" });
    r
}

/// Serve MCP on stdin/stdout until the client closes it.
pub fn main(_args: Vec<String>) -> ExitCode {
    match super::runtime() {
        Ok(rt) => rt.block_on(serve()),
        Err(e) => {
            eprintln!("databrain-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn serve() -> ExitCode {
    let path = workspace_path();
    // stderr and a file only: stdout carries the MCP protocol.
    crate::logging::init("databrain-mcp", path.parent(), true);
    let ws = match Workspace::open(&path) {
        Ok(w) => Arc::new(w),
        Err(e) => {
            tracing::error!("cannot open workspace {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let (engine, hub) = engine(&path, ws);
    let served = serve_on(engine, hub, tokio::io::BufReader::new(tokio::io::stdin()), tokio::io::stdout()).await;
    if let Err(e) = served {
        tracing::error!("MCP server stopped: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Serve MCP on `reader` / `writer` until the client closes its end, then
/// leave nothing behind: the server's queries leave the app's Running now,
/// and its results and DuckDB work kept on disk are deleted.
pub async fn serve_until_closed<R, W>(server: &McpServer, reader: R, writer: W) -> std::io::Result<()>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let served = server.serve(reader, writer).await;
    super::end_process(&server.engine);
    served
}
