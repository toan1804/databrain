//! Running SQL: statement spans, parameters, run and cancel, transactions,
//! query plans, saving text to files.

use super::*;

// ------------------------------------------------------------ running queries

#[derive(Debug, Serialize, PartialEq, Eq, ts_rs::TS)]
#[ts(export)]
pub struct Span {
    /// UTF-16 offsets.
    pub start: usize,
    pub end: usize,
    pub sql: String,
}

/// The editor's statements, as the user's run splits them: a combined
/// query's parts in their connections' dialects.
fn split_for_editor(state: &AppState, kind: ConnectorKind, text: &str) -> Vec<databrain_connector_core::sql::StatementSpan> {
    if !text.contains('@') {
        return split_statements(text, kind);
    }
    let all = state.workspace.list_connections().unwrap_or_default();
    databrain_connector_core::sql::split_statements_with_parts(text, kind, &mut |r| databrain_workspace::part_kind(&all, r))
}

/// Statement under the cursor (`cursor` is a UTF-16 offset).
pub fn statement_at_cursor(state: &AppState, kind: ConnectorKind, text: &str, cursor: usize) -> Option<Span> {
    let spans = split_for_editor(state, kind, text);
    let byte = utf16_to_byte(text, cursor);
    statement_at(&spans, byte).map(|s| Span { start: byte_to_utf16(text, s.start), end: byte_to_utf16(text, s.end), sql: s.sql.clone() })
}

/// Every statement of `text` (UTF-16 offsets).
pub fn statement_spans(state: &AppState, kind: ConnectorKind, text: &str) -> Vec<Span> {
    split_for_editor(state, kind, text).into_iter().map(|s| Span { start: byte_to_utf16(text, s.start), end: byte_to_utf16(text, s.end), sql: s.sql }).collect()
}

/// A combined statement of the editor and its parts (UTF-16 offsets).
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct CombinedStatementView {
    pub start: usize,
    pub end: usize,
    pub parts: Vec<CombinedPartView>,
    /// Why it can't run as written (a part not closed, a MongoDB part, …),
    /// and where. A part's unknown connection is on the part.
    pub error: Option<CombinedErrorView>,
    /// It holds what may be a part (`AS (@…`) but doesn't start with
    /// `WITH`: it doesn't run as a combined query, and its text is not sent
    /// to the AI (the backend can't tell which connections it names).
    pub loose: bool,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct CombinedPartView {
    /// The CTE's name.
    pub name: String,
    /// `@name` as written, without the `@` (`Sales PG`, `id:c-42`).
    pub reference: String,
    /// Its body, `(` to `)` inclusive.
    pub body_start: usize,
    pub body_end: usize,
    /// What is inside the body after `@connection`: the part's own text.
    pub inner_start: usize,
    pub inner_end: usize,
    pub sql: String,
    pub connection: Option<PartConnectionView>,
    /// Why no saved connection is the one it names (the run's message).
    pub unknown: Option<String>,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct PartConnectionView {
    pub id: String,
    pub name: String,
    pub kind: ConnectorKind,
    pub env: databrain_workspace::EnvTag,
    pub read_only: bool,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct CombinedErrorView {
    pub message: String,
    pub position: usize,
}

/// The combined statements of an editor text and their parts, each part's
/// connection found as a run finds it, for the editor (its marks, the
/// window ghost text sends, what the assistant's context leaves out).
/// Statements without a part aren't listed.
pub fn combined_parts(state: &AppState, kind: ConnectorKind, text: &str) -> Vec<CombinedStatementView> {
    use databrain_connector_core::sql::{ConnectionRef, looks_combined, parse_combined, part_ref_positions};
    if !text.contains('@') || part_ref_positions(text).is_empty() {
        return Vec::new();
    }
    let all = state.workspace.list_connections().unwrap_or_default();
    // An unknown connection's part is read with the tab's dialect, as the splitter reads it.
    let fallback = if kind.traits().language == databrain_connector_core::QueryLanguage::Sql { kind } else { ConnectorKind::Duckdb };
    let utf16 = |b: usize| byte_to_utf16(text, b);
    let mut out = Vec::new();
    for s in split_for_editor(state, kind, text) {
        if part_ref_positions(&s.sql).is_empty() {
            continue;
        }
        let at = |b: usize| utf16(s.start + b);
        let mut view = CombinedStatementView { start: utf16(s.start), end: utf16(s.end), parts: Vec::new(), error: None, loose: false };
        if !looks_combined(&s.sql) {
            view.loose = true;
            out.push(view);
            continue;
        }
        let mut found: std::collections::HashMap<ConnectionRef, Result<ConnectionProfile, String>> = std::collections::HashMap::new();
        let parsed = parse_combined(&s.sql, &mut |r| {
            let p = match r {
                ConnectionRef::Id(id) => all.iter().find(|c| c.id == *id).cloned().ok_or_else(|| format!("no connection has the id {id:?}")),
                ConnectionRef::Name(n) => databrain_workspace::find_connection(&all, n, "").cloned(),
            };
            let kind = p.as_ref().map_or(fallback, |p| p.config.kind);
            found.insert(r.clone(), p);
            Ok(kind)
        });
        match parsed {
            Ok(Some(c)) => {
                view.parts = c
                    .parts
                    .into_iter()
                    .map(|p| {
                        let lead = s.sql[..p.sql_span.start].len() - s.sql[..p.sql_span.start].trim_end().len();
                        let (connection, unknown) = match found.get(&p.connection) {
                            Some(Ok(c)) => (
                                Some(PartConnectionView {
                                    id: c.id.clone(),
                                    name: c.name.clone(),
                                    kind: c.config.kind,
                                    env: c.env,
                                    read_only: c.config.read_only,
                                    color: c.color.clone(),
                                }),
                                None,
                            ),
                            Some(Err(m)) => (None, Some(m.clone())),
                            None => (None, Some(format!("no connection named {:?}", p.connection.to_string()))),
                        };
                        CombinedPartView {
                            name: p.name,
                            reference: p.connection.to_string(),
                            body_start: at(p.body_span.start),
                            body_end: at(p.body_span.end),
                            inner_start: at(p.sql_span.start - lead),
                            inner_end: at(p.body_span.end - 1),
                            sql: p.sql,
                            connection,
                            unknown,
                        }
                    })
                    .collect();
            }
            // A WITH whose `@` doesn't read as a part (`with a as (select @x)`) isn't one.
            Ok(None) => view.loose = true,
            Err(e) => view.error = Some(CombinedErrorView { message: e.message, position: at(e.position) }),
        }
        out.push(view);
    }
    out
}

/// Write a text file chosen in a save dialog (diagram exports).
pub fn save_text_file(path: &str, contents: &str) -> Result<()> {
    std::fs::write(path, contents).map_err(|e| EngineError::new("io", format!("Could not write {path}: {e}")))
}

/// Write a binary file given as base64 (PNG export).
pub fn save_base64_file(path: &str, data: &str) -> Result<()> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).map_err(|e| EngineError::new("invalid", format!("Bad image data: {e}")))?;
    std::fs::write(path, bytes).map_err(|e| EngineError::new("io", format!("Could not write {path}: {e}")))
}

/// A `:name` parameter in the editor (UTF-16 offsets).
#[derive(Debug, Clone, Serialize)]
pub struct ParamSpanView {
    pub name: String,
    pub from: usize,
    pub to: usize,
    /// Oracle `&name`: replaced by the value as typed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub textual: bool,
}

/// `:name` parameters of an editor text (not in strings/comments, not `::` casts).
pub fn sql_parameters(kind: ConnectorKind, text: &str) -> Vec<ParamSpanView> {
    databrain_connector_core::sql::find_parameters(text, kind)
        .into_iter()
        .map(|p| ParamSpanView { from: byte_to_utf16(text, p.start), to: byte_to_utf16(text, p.end), name: p.name, textual: p.textual })
        .collect()
}

/// The SQL each parameter value becomes (`None` = empty), for the editor's preview.
pub fn preview_parameters(
    kind: ConnectorKind,
    values: std::collections::HashMap<String, databrain_connector_core::sql::ParamValue>,
) -> std::collections::HashMap<String, Option<String>> {
    values.into_iter().map(|(k, v)| (k, databrain_connector_core::sql::render_param(&v, kind))).collect()
}

pub fn run_query(state: &AppState, req: RunRequest) -> Result<RunResponse> {
    run_query_replacing(state, req, None)
}

/// Run the statement of output `handle` again as that result only (the
/// grid's saved edits shown again): the tab's other results stay.
pub fn rerun_output(state: &AppState, req: RunRequest, handle: &str) -> Result<RunResponse> {
    run_query_replacing(state, req, Some(handle))
}

fn run_query_replacing(state: &AppState, mut req: RunRequest, replaces: Option<&str>) -> Result<RunResponse> {
    let text = req.sql.clone();
    // The engine works in bytes; the UI's base offset is UTF-16.
    let base_utf16 = req.base_offset;
    req.base_offset = 0;
    let started = match replaces {
        Some(h) => state.engine.rerun_output(req, h),
        None => state.engine.run(req),
    };
    // A refusal before the run names its statement in the UI's offsets too.
    let mut resp = started.map_err(|mut e| {
        if let Some(s) = e.statement.as_mut() {
            s.start = base_utf16 + byte_to_utf16(&text, s.start);
            s.end = base_utf16 + byte_to_utf16(&text, s.end);
        }
        e
    })?;
    let statements = match &mut resp {
        RunResponse::Started { statements, .. } => statements,
        RunResponse::NeedsConfirmation { statements, .. } => statements,
    };
    for s in statements.iter_mut() {
        s.start = base_utf16 + byte_to_utf16(&text, s.start);
        s.end = base_utf16 + byte_to_utf16(&text, s.end);
    }
    Ok(resp)
}

pub fn cancel_query(state: &AppState, job_id: &str) -> bool {
    state.engine.cancel(job_id)
}

pub fn close_tab(state: &AppState, tab_id: &str) {
    state.engine.close_tab(tab_id);
    state.engine.set_manual_commit(tab_id, false);
}

/// Manual commit on or off for a tab (its writes then wait for Commit).
pub fn set_auto_commit(state: &AppState, tab_id: &str, on: bool) {
    state.engine.set_manual_commit(tab_id, !on);
}

/// Whether the tab's session on the connection has an open transaction.
pub fn transaction_state(state: &AppState, connection_id: &str, session_key: &str) -> bool {
    state.engine.in_transaction(connection_id, session_key)
}

/// COMMIT or ROLLBACK the tab's transaction; returns whether one is still open.
pub async fn end_transaction(state: &AppState, connection_id: &str, session_key: &str, commit: bool) -> Result<bool> {
    state.engine.end_transaction(connection_id, session_key, commit).await
}

/// The query plan of one statement, on the tab's session (`analyze` runs it: reads only).
pub async fn explain_plan(
    state: &AppState,
    connection_id: &str,
    session_key: &str,
    sql: &str,
    analyze: bool,
    params: &std::collections::HashMap<String, databrain_connector_core::sql::ParamValue>,
) -> Result<databrain_query_engine::plan::QueryPlan> {
    let kind = state.workspace.get_connection(connection_id)?.config.kind;
    let sql = databrain_connector_core::sql::substitute_parameters(sql, kind, params)
        .map_err(|names| invalid(format!("Enter a value for {}", names.iter().map(|n| format!(":{n}")).collect::<Vec<_>>().join(", "))))?;
    state.engine.explain(connection_id, session_key, &sql, analyze).await
}

/// What one statement would scan, asked of the database without running it
/// (BigQuery dry run, Snowflake and Databricks EXPLAIN): the cost preview.
pub async fn estimate_cost(
    state: &AppState,
    connection_id: &str,
    session_key: &str,
    sql: &str,
    params: &std::collections::HashMap<String, databrain_connector_core::sql::ParamValue>,
    auto: bool,
) -> Result<databrain_connector_core::CostEstimate> {
    // A combined query: its parts, each bound and estimated on its connection.
    if databrain_connector_core::sql::looks_combined(sql)
        && let Some(e) = state.engine.estimate_combined(connection_id, session_key, sql, params, auto).await?
    {
        return Ok(e);
    }
    let kind = state.workspace.get_connection(connection_id)?.config.kind;
    let sql = databrain_connector_core::sql::substitute_parameters(sql, kind, params)
        .map_err(|names| invalid(format!("Enter a value for {}", names.iter().map(|n| format!(":{n}")).collect::<Vec<_>>().join(", "))))?;
    state.engine.estimate_cost(connection_id, session_key, &sql).await
}
