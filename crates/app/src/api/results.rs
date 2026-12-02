//! Results: pages, find, stats, export and copy, editing rows, related
//! rows, loading a result into a table.

use super::*;

// ------------------------------------------------------------ results

pub fn result_info(state: &AppState, result_id: &str) -> Result<ResultInfo> {
    Ok(state.results().get(result_id)?.lock().info())
}

pub async fn fetch_page(state: &AppState, result_id: String, view: ViewSpec, offset: usize, limit: usize) -> Result<Page> {
    let rs = state.results().get(&result_id)?;
    blocking(move || {
        // A result on disk: its view is built without holding its lock.
        Ok(databrain_result_store::with_view(&rs, &view, |g| g.page(&view, offset, limit.min(MAX_PAGE)))?)
    })
    .await
}

pub async fn find_in_result(
    state: &AppState,
    result_id: String,
    view: ViewSpec,
    query: String,
    columns: Option<Vec<usize>>,
    limit: usize,
    whole_word: bool,
) -> Result<FindResult> {
    let rs = state.results().get(&result_id)?;
    blocking(move || Ok(databrain_result_store::find(&rs, &view, &query, columns.as_deref(), limit.clamp(1, 100_000), whole_word)?)).await
}

/// Count / distinct / sum / min / max / avg of the selected cells.
pub async fn summarize_selection(
    state: &AppState,
    result_id: String,
    view: ViewSpec,
    columns: Vec<usize>,
    offset: usize,
    limit: usize,
) -> Result<databrain_result_store::SelectionSummary> {
    let rs = state.results().get(&result_id)?;
    blocking(move || Ok(databrain_result_store::with_view(&rs, &view, |g| g.summarize(&view, &columns, offset, limit.min(MAX_COPY_ROWS)))?)).await
}

pub async fn column_stats(state: &AppState, result_id: String, view: ViewSpec, column: usize) -> Result<ColumnStats> {
    let rs = state.results().get(&result_id)?;
    blocking(move || Ok(databrain_result_store::column_stats(&rs, &view, column)?)).await
}

/// Export the view to a user-chosen file. Returns rows written.
pub async fn export_result(state: &AppState, result_id: String, view: ViewSpec, options: ExportOptions, path: String) -> Result<u64> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(invalid("Export path must be absolute"));
    }
    let rs = state.results().get(&result_id)?;
    blocking(move || {
        // Written a batch at a time: a result on disk is never read whole.
        let named = |e: databrain_export::ExportError| EngineError::new("invalid", format!("{}: {e}", path.display()));
        let schema = rs.lock().schema();
        let mut w = databrain_export::FileWriter::create(&path, schema, options).map_err(named)?;
        let mut failed = None;
        let r = databrain_result_store::for_each_batch(&rs, &view, 10_000, &mut |b| {
            w.write(&b).map_err(|e| {
                let msg = e.to_string();
                failed = Some(e);
                databrain_result_store::Error::Spill(msg)
            })
        });
        match (r, failed) {
            (_, Some(e)) => Err(named(e)),
            (Err(e), None) => Err(e.into()),
            (Ok(()), None) => w.finish().map_err(named),
        }
    })
    .await
}

/// UI event channel for the progress of full exports (`{export_id, phase, rows, bytes}`).
pub const EXPORT_EVENT: &str = "export-progress";

/// Run the query that produced a result again, without the row limit, and
/// write all its rows to `path` (grid filters and sorting don't apply).
/// Progress goes to the UI on [`EXPORT_EVENT`].
pub async fn export_full_result(state: &AppState, result_id: &str, options: ExportOptions, path: String, export_id: &str) -> Result<u64> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(invalid("Export path must be absolute"));
    }
    let o = state.engine.outputs().by_result(result_id).ok_or_else(|| invalid("The query of this result is no longer known; run it again"))?;
    let ui = state.ui.clone();
    let id = export_id.to_string();
    let progress = move |p: databrain_query_engine::ExportProgress| {
        let mut v = serde_json::to_value(p).unwrap_or_default();
        v["export_id"] = serde_json::Value::String(id.clone());
        ui.emit(EXPORT_EVENT, v);
    };
    state.engine.export_query(export_id, &o.connection_id, Some(o.session()), &o.sql, &path, options, &progress).await
}

/// Serialize rows `[offset, offset+limit)` of the view (optionally a subset of
/// columns) for the clipboard.
pub async fn copy_rows(state: &AppState, result_id: String, view: ViewSpec, offset: usize, limit: usize, options: ExportOptions) -> Result<String> {
    let rs = state.results().get(&result_id)?;
    blocking(move || {
        let (schema, batch) = databrain_result_store::with_view(&rs, &view, |g| {
            let (b, _) = g.view_slice(&view, offset, limit.min(MAX_COPY_ROWS))?;
            Ok((g.schema(), b))
        })?;
        export_to_string(schema, [&batch], options).map_err(|e| EngineError::new("internal", e.to_string()))
    })
    .await
}

pub fn release_result(state: &AppState, result_id: &str) -> bool {
    let freed = state.engine.outputs().release_result(result_id);
    if freed {
        state.engine.outputs_changed();
    }
    freed
}

// ------------------------------------------------------------ editing results

fn edit_source(state: &AppState, result_id: &str) -> Result<(databrain_query_engine::OutputInfo, databrain_connector_core::arrow::datatypes::SchemaRef)> {
    let o = state.engine.outputs().by_result(result_id).ok_or_else(|| invalid("This result is no longer available; run the query again"))?;
    let schema = state.results().get(result_id)?.lock().schema();
    Ok((o, schema))
}

/// The table a result can be edited in (or why not).
pub async fn edit_target(state: &AppState, result_id: &str) -> Result<databrain_query_engine::edit::EditTarget> {
    let (o, schema) = edit_source(state, result_id)?;
    state.engine.edit_target(&o, &schema, true).await
}

/// The one table a result's query reads (per-table grid settings); `None`
/// for other queries and results that are gone.
pub fn result_source(state: &AppState, result_id: &str) -> Result<Option<databrain_query_engine::edit::ResultSource>> {
    let Some(o) = state.engine.outputs().by_result(result_id) else { return Ok(None) };
    let kind = state.workspace.get_connection(&o.connection_id)?.config.kind;
    Ok(databrain_query_engine::edit::result_source(&o, kind))
}

/// The SQL the pending changes run (built here, not taken from the UI).
pub fn edit_preview(
    state: &AppState,
    result_id: &str,
    target: &databrain_query_engine::edit::EditTarget,
    changes: &[databrain_query_engine::edit::RowChange],
) -> Result<Vec<databrain_query_engine::edit::EditStatement>> {
    let (_, schema) = edit_source(state, result_id)?;
    state.engine.edit_statements(target, &schema, changes)
}

/// Save the pending changes on the session the result came from.
pub async fn apply_edits(
    state: &AppState,
    result_id: &str,
    changes: Vec<databrain_query_engine::edit::RowChange>,
) -> Result<databrain_query_engine::edit::ApplyReport> {
    apply_edits_confirmed(state, result_id, changes, false).await
}

/// [`apply_edits`]; `confirmed`: the user agreed to save on a production
/// connection (refused there without it, code `needs_confirmation`).
pub async fn apply_edits_confirmed(
    state: &AppState,
    result_id: &str,
    changes: Vec<databrain_query_engine::edit::RowChange>,
    confirmed: bool,
) -> Result<databrain_query_engine::edit::ApplyReport> {
    let (o, schema) = edit_source(state, result_id)?;
    // The target again (not the UI's copy), read from the database: the key
    // and columns it allows now.
    let target = state.engine.edit_target(&o, &schema, false).await?;
    let stmts = state.engine.edit_statements(&target, &schema, &changes)?;
    state.engine.apply_edits_with(&target, o.session(), &stmts, confirmed).await
}

/// Foreign keys from and to the table a result was read from.
pub async fn result_links(state: &AppState, result_id: &str) -> Result<Vec<databrain_query_engine::related::ResultLink>> {
    let (o, schema) = edit_source(state, result_id)?;
    state.engine.result_links(&o, &schema).await
}

/// The query for the rows a link leads to from the given rows' values.
pub fn related_rows_sql(state: &AppState, result_id: &str, link: &databrain_query_engine::related::ResultLink, rows: &[Vec<Option<String>>]) -> Result<String> {
    let (o, schema) = edit_source(state, result_id)?;
    state.engine.related_rows_sql(&o.connection_id, &schema, link, rows)
}

/// Where and how to load a result's rows ("Load into…" on the grid).
#[derive(Debug, Clone, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct LoadResultArgs {
    pub target_connection_id: String,
    pub table: String,
    #[serde(default)]
    pub mode: databrain_workspace::LoadMode,
    #[serde(default)]
    pub key_columns: Vec<String>,
    #[serde(default = "default_true")]
    pub create_table: bool,
    /// The user confirmed writing into a production connection.
    #[serde(default)]
    pub confirmed: bool,
    /// The result was cut short (row limit or memory): run its query again
    /// and load every row it returns, streamed, instead of the rows held.
    #[serde(default)]
    pub every_row: Option<bool>,
    /// "No rows empties the table": with no rows, Delete rows then insert,
    /// Replace table and Sync leave the table empty instead of being refused.
    #[serde(default)]
    pub empty_clears: Option<bool>,
}

fn default_true() -> bool {
    true
}

impl LoadResultArgs {
    fn spec(&self) -> databrain_query_engine::LoadSpec {
        databrain_query_engine::LoadSpec {
            table: self.table.trim().to_string(),
            mode: self.mode,
            key_columns: self.key_columns.clone(),
            create_table: self.create_table,
            confirmed: self.confirmed,
            empty_clears: self.empty_clears.unwrap_or(false),
            // Shown only to the user who loads (the dialog), never kept for the assistant.
            key_values_in_error: true,
            ..Default::default()
        }
    }
}

/// UI event channel of loads from the grid (`{load_id, done, total}`).
pub const LOAD_EVENT: &str = "load-progress";

static LOADS: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<String, databrain_connector_core::CancellationToken>>> =
    std::sync::LazyLock::new(Default::default);

struct LoadProgress {
    ui: Arc<dyn crate::ai_api::UiBridge>,
    id: String,
}

impl databrain_query_engine::LoadObserver for LoadProgress {
    fn event(&self, e: databrain_query_engine::LoadEvent) {
        if let databrain_query_engine::LoadEvent::Progress { done, total, .. } = e {
            self.ui.emit(LOAD_EVENT, serde_json::json!({"load_id": self.id, "done": done, "total": total}));
        }
    }
}

/// Copy the rows of a result (what was fetched) into a table of a
/// connection, with the job load code: append / truncate / replace /
/// update / merge, creating a missing table.
pub async fn load_result(state: &AppState, result_id: &str, args: LoadResultArgs, load_id: &str) -> Result<databrain_query_engine::LoadReport> {
    let o = state.engine.outputs().by_result(result_id).ok_or_else(|| invalid("This result is no longer available; run the query again"))?;
    let target = state.workspace.get_connection(&args.target_connection_id)?;
    if target.config.read_only {
        return Err(invalid(format!("Connection \"{}\" is read-only", target.name)));
    }
    let cancel = databrain_connector_core::CancellationToken::new();
    LOADS.lock().insert(load_id.to_string(), cancel.clone());
    let tab = databrain_workspace::SessionRole::Load(load_id.to_string()).key();
    let obs = LoadProgress { ui: state.ui.clone(), id: load_id.to_string() };
    let r = if args.every_row == Some(true) && o.truncated {
        // Masks and the AI's rules applied to what the AI or a client ran:
        // only the user's own query is run again as the user.
        if o.origin != databrain_workspace::Origin::User {
            LOADS.lock().remove(load_id);
            return Err(invalid("Only your own queries run again for a load; this result came from the AI or a client. Load the rows it holds instead."));
        }
        state.engine.load_query(&o.connection_id, &o.session_key, &o.sql, &args.target_connection_id, &tab, &args.spec(), &cancel, &obs).await
    } else {
        state.engine.write_output(&o.handle, &args.target_connection_id, &tab, &args.spec(), &cancel, &obs).await
    };
    LOADS.lock().remove(load_id);
    state.engine.close_tab(&tab);
    r
}

/// Stop a running [`load_result`].
pub fn cancel_load(load_id: &str) -> bool {
    LOADS.lock().get(load_id).map(|c| c.cancel()).is_some()
}

/// Check a load of a result without keeping any change (its first 1,000 rows).
pub async fn dry_run_result_load(state: &AppState, result_id: &str, args: LoadResultArgs) -> Result<databrain_query_engine::LoadDryRun> {
    let rows = state.engine.result_rows(result_id)?;
    let mut left = 1000usize;
    let mut sample = Vec::new();
    for b in rows.batches {
        if left == 0 {
            break;
        }
        let n = b.num_rows().min(left);
        sample.push(b.slice(0, n));
        left -= n;
    }
    let rows = databrain_query_engine::LoadRows { schema: rows.schema, batches: sample };
    let tab = databrain_workspace::SessionRole::Load(format!("check:{}", uuid::Uuid::new_v4())).key();
    let r = state.engine.dry_run_load(Some(&rows), None, &args.target_connection_id, &tab, &args.spec()).await;
    state.engine.close_tab(&tab);
    Ok(r)
}

/// Which parts of a load target path exist (catalog, schema, table), as
/// "Load into…" and job load steps show it while the path is typed.
pub async fn check_load_target(state: &AppState, connection_id: &str, table: &str) -> Result<databrain_query_engine::LoadTarget> {
    state.engine.check_load_target(connection_id, table).await
}

// ------------------------------------------------------------ test data

/// Columns of a table and what generated test data would put in each.
pub async fn test_data_plan(state: &AppState, connection_id: &str, schema: &str, name: &str) -> Result<databrain_query_engine::testdata::TestDataPlan> {
    state.engine.test_data_plan(connection_id, schema, name).await
}

/// The plan from the AI index or the explorer cache, without a database
/// call (`None` when neither has the table): shown while the live plan loads.
pub fn cached_test_data_plan(
    state: &AppState,
    connection_id: &str,
    schema: &str,
    name: &str,
) -> Result<Option<databrain_query_engine::testdata::TestDataPlan>> {
    state.engine.cached_test_data_plan(connection_id, schema, name)
}

/// Generated rows, stored as an output (grid preview, "Load into…").
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct TestDataOutput {
    pub output: databrain_query_engine::OutputInfo,
    /// The seed used: the same seed makes the same rows again.
    #[ts(as = "f64")]
    pub seed: u64,
    pub notes: Vec<String>,
    /// The table, quoted as the database needs it (the load target).
    pub table: String,
}

/// Make up rows for a table from its column types. Nothing is written: the
/// rows become an output, which the existing load path ("Load into…",
/// [`load_result`]) writes into the table when the user asks. A new
/// generation for the same table frees the previous one.
///
/// With `ai`, an AI model first writes rows for the text columns (or every
/// column it may write) from the table's structure; `request_id` lets
/// `ai_cancel` stop it.
pub async fn generate_test_data(
    state: &AppState,
    connection_id: &str,
    schema: &str,
    name: &str,
    spec: databrain_query_engine::testdata::TestDataSpec,
    ai: Option<databrain_ai::testdata::TestDataAi>,
    request_id: Option<String>,
) -> Result<TestDataOutput> {
    // Stop (`ai_cancel(request_id)`) works from the start: reading the
    // table, the AI's calls, and making the rows.
    let cancel = tokio_util::sync::CancellationToken::new();
    let _run = request_id.map(|id| crate::ai_api::track_run(state, id, cancel.clone()));
    let work = async {
        let sample = match &ai {
            Some(ai) => match state.engine.test_data_ai_ask(connection_id, schema, name, &spec, ai.all_columns, ai.rows).await? {
                Some(ask) => Some(crate::ai_api::ai_test_data(state, connection_id, ai, &ask, &cancel).await?),
                None => None,
            },
            None => None,
        };
        let mut data = state.engine.generate_test_data_with(connection_id, schema, name, &spec, sample.as_ref()).await?;
        if ai.is_some() && sample.is_none() {
            data.notes.push("No column for the AI to write: every value was made up as usual.".into());
        }
        Ok::<_, EngineError>(data)
    };
    let data = tokio::select! {
        r = work => r?,
        _ = cancel.cancelled() => return Err(EngineError::new("cancelled", "Stopped")),
    };
    store_test_data(state, connection_id, schema, name, spec.rows, data)
}

/// Patterns the AI suggests for a table's columns ("Suggest with AI" in
/// Generate test data), keeping only those that work for their column.
/// `request_id` lets `ai_cancel` stop it.
pub async fn suggest_test_data_patterns(
    state: &AppState,
    connection_id: &str,
    schema: &str,
    name: &str,
    spec: databrain_query_engine::testdata::TestDataSpec,
    ai: databrain_ai::testdata::TestDataAi,
    request_id: Option<String>,
) -> Result<std::collections::HashMap<String, String>> {
    let cancel = tokio_util::sync::CancellationToken::new();
    let _run = request_id.map(|id| crate::ai_api::track_run(state, id, cancel.clone()));
    let work = async {
        let Some(ask) = state.engine.test_data_ai_ask(connection_id, schema, name, &spec, true, 1).await? else {
            return Ok(Default::default());
        };
        let suggested = crate::ai_api::ai_test_data_patterns(state, connection_id, &ai, &ask, &cancel).await?;
        state.engine.test_data_valid_patterns(connection_id, schema, name, suggested).await
    };
    tokio::select! {
        r = work => r,
        _ = cancel.cancelled() => Err(EngineError::new("cancelled", "Stopped")),
    }
}

/// Generated rows as an output of the table's test data tab (freeing the
/// previous one).
pub(crate) fn store_test_data(
    state: &AppState,
    connection_id: &str,
    schema: &str,
    name: &str,
    rows: u32,
    data: databrain_query_engine::testdata::TestData,
) -> Result<TestDataOutput> {
    let profile = state.workspace.get_connection(connection_id)?;
    let tab = databrain_workspace::SessionRole::TestData(format!("{connection_id}:{schema}.{name}")).key();
    let outputs = state.engine.outputs();
    outputs.close_tab(&tab);
    let id = uuid::Uuid::new_v4().to_string();
    let rs = state.results().insert_complete(id, data.rows.schema.clone(), data.rows.batches, false);
    let info = rs.lock().info();
    let output = outputs.add(databrain_query_engine::NewOutput {
        result: info,
        connection_id: connection_id.to_string(),
        connection_name: profile.name,
        kind: profile.config.kind,
        sql: format!("-- Test data for {} ({} rows, seed {})", data.table, rows, data.seed),
        tab_id: tab,
        statement_index: 0,
        row_limit: None,
        origin: databrain_workspace::Origin::User,
        session_key: String::new(),
        part: None,
        part_of: None,
        started_at: None,
        write_seq: None,
    });
    state.engine.outputs_changed();
    Ok(TestDataOutput { output, seed: data.seed, notes: data.notes, table: data.table })
}
