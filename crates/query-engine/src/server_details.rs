//! Server details (docs/design/ai-and-query-trace.md §4.3): what the
//! server recorded about a finished run, read when the user clicks. Only
//! the app asks (the `server_details` command): the assistant and MCP
//! clients have no tool for it.

use std::time::Duration;

use databrain_connector_core::server_details::no_server;
use databrain_connector_core::{RunRef, ServerDetails};
use serde::Deserialize;

use crate::{QueryEngine, Result};

/// The run Server details looks up, as the app knows it: its trace's ids,
/// its text and times, and the session it ran in when that may still be
/// open (a tab's).
#[derive(Debug, Clone, Default, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct ServerDetailsRequest {
    /// The tab (session key) it ran in: its session's server id is read
    /// now when the trace has none (the first click).
    #[serde(default)]
    pub session_key: Option<String>,
    #[serde(default)]
    pub query_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    pub sql: String,
    #[ts(as = "f64")]
    pub started_at_ms: i64,
    #[ts(as = "f64")]
    pub duration_ms: i64,
    /// The user agreed to what it costs (a [`ServerDetails::Confirm`]).
    #[serde(default)]
    pub confirmed: bool,
}

/// At most this long: a statistics read, not a query.
const LIMIT: Duration = Duration::from_secs(20);

impl QueryEngine {
    /// Server details of a run on `connection_id`, on its metadata session
    /// (never the session the user works in).
    pub async fn server_details(&self, connection_id: &str, req: ServerDetailsRequest) -> Result<ServerDetails> {
        let profile = crate::blocking(|| self.workspace().get_connection(connection_id))?;
        if let Some(reason) = no_server(profile.config.kind) {
            return Ok(ServerDetails::Unsupported { reason: reason.into() });
        }
        let mut session_id = req.session_id.filter(|s| !s.is_empty());
        if session_id.is_none()
            && let Some(key) = req.session_key.as_deref().filter(|k| !k.is_empty())
        {
            // Refused while a statement runs there: then matched by text.
            session_id = self.session_server_id(connection_id, key).await.ok().flatten();
        }
        let run = RunRef {
            query_id: req.query_id.filter(|s| !s.is_empty()),
            session_id,
            sql: req.sql,
            started_at_ms: req.started_at_ms,
            duration_ms: req.duration_ms,
            user: profile.config.auth.user().map(str::to_string),
            redshift: profile.config.is_redshift(),
            confirmed: req.confirmed,
        };
        let read = self.with_meta(connection_id, move |s| {
            let run = run.clone();
            async move { s.server_details(&run).await }
        });
        match tokio::time::timeout(LIMIT, read).await {
            Ok(r) => r,
            Err(_) => Err(crate::EngineError::new("timeout", format!("The server took more than {} s to answer", LIMIT.as_secs()))),
        }
    }
}
