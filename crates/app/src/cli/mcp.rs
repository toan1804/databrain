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
    let hub = EventHub::new(Arc::new(Quiet));
    let slot = databrain_connector_core::external::ExternalTablesSlot::new();
    // Same credential store as the app (keychain or the local vault).
    let vault_dir = path.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let secrets = Arc::new(SwitchableStore::new(crate::api::saved_store_kind(&ws), &vault_dir));
    // System-engine builds: the DuckDB library installed on the computer.
    #[cfg(feature = "duckdb-system")]
    if let Some(e) = crate::api::load_duckdb_engine_from_settings(&ws).error {
        tracing::warn!("DuckDB engine not loaded ({e}); DuckDB connections and outputs won't work");
    }
    // The Instant Client folder the app installed or chose, also when that
    // happens while this server runs (read before each load).
    crate::api::follow_oracle_client_setting(&ws);
    let engine = QueryEngine::new(crate::api::registry_with_outputs(Some(slot.clone())), ws.clone(), secrets, Arc::new(ResultStore::new()), hub.clone());
    slot.set(engine.external_tables());
    // Listed in the app (History → Running now) as the MCP server's, and stoppable from there.
    engine.set_owner_kind("mcp");
    crate::api::apply_results_memory_to(&engine);
    // Pinned outputs saved by the app are readable (read-only use) here too.
    if let Some(dir) = path.parent() {
        engine.outputs().set_snapshot_dir(dir.join("outputs"));
        crate::api::set_duckdb_spill_dir(dir);
        crate::api::set_results_spill(&engine, dir);
        // Extensions copied there by the app.
        #[cfg(feature = "duckdb")]
        databrain_connector_duckdb::set_extension_dir(Some(dir.join("duckdb_extensions").to_string_lossy().into_owned()));

        // The thin Oracle driver downloaded by the app, and where it comes from.
        crate::api::oracle_agent_settings(&ws, dir);
    }
    let server = McpServer { engine, hub };
    let stdin = tokio::io::BufReader::new(tokio::io::stdin());
    if let Err(e) = serve_until_closed(&server, stdin, tokio::io::stdout()).await {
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
    server.engine.unpublish();
    crate::api::remove_spill_folders(&server.engine);
    served
}
