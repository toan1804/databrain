//! DataBrain desktop host: wires the Rust backend into Tauri commands/events.

pub mod ai_api;
pub mod api;
pub mod background;
pub mod cli;
mod commands;
pub mod conn_io;
pub mod dbr_install;
pub mod diagnostics;
pub mod events;
pub mod handoff;
pub mod jobs;
pub mod logging;
pub mod meta_writer;
#[cfg(target_os = "macos")]
mod notify_mac;
pub mod paths;
#[cfg(target_os = "macos")]
mod quit_mac;
pub mod sql_files;
pub mod sysmem;
pub mod updates;

use std::sync::Arc;

use api::{AppState, ConnectionView, SaveConnectionArgs, Span};
use databrain_auth::SwitchableStore;
use databrain_connector_core::{ConnectionConfig, ConnectorInfo, ConnectorKind, DbObject, ObjectDetail, SchemaInfo};
use databrain_export::ExportOptions;
use databrain_query_engine::{EngineError, EventSink, JobEvent, RunRequest, RunResponse, TestResult};
use databrain_result_store::{ColumnStats, FindResult, Page, ResultInfo, ViewSpec};
use databrain_workspace::{ConnectionProfile, Folder, FolderKind, HistoryEntry, HistoryQuery, SavedQuery, TabState, Workspace};
use tauri::{AppHandle, Emitter, Manager, State};

/// Name of the event carrying [`JobEvent`] payloads.
pub const JOB_EVENT: &str = "job-event";

/// Said to the UI when `dbr` has handed something to open ([`DbrOpens`]).
pub const DBR_OPEN_EVENT: &str = "dbr-open";

/// Said to the UI when a job run's notification was clicked ([`JOB_RUN_OPENS`]).
pub const JOB_RUN_OPEN_EVENT: &str = "job-run-open";

/// Job runs whose notification was clicked, kept until the UI takes them
/// (`take_job_run_opens`): the click that started the app waits for the UI.
pub(crate) static JOB_RUN_OPENS: parking_lot::Mutex<Vec<background::JobRunRef>> = parking_lot::Mutex::new(Vec::new());

/// The app, once set up (a notification's click can come before).
#[cfg(target_os = "macos")]
static APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

/// A click on a job run's notification: queued for the UI, the window
/// brought to the front.
#[cfg(target_os = "macos")]
fn open_job_run(run: background::JobRunRef) {
    JOB_RUN_OPENS.lock().push(run);
    let Some(app) = APP.get() else { return };
    let _ = app.emit(JOB_RUN_OPEN_EVENT, ());
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Files the system asked to open before the app had set up (a double-click
/// that started it): moved into [`DbrOpens`] then.
static EARLY_OPENS: parking_lot::Mutex<Vec<handoff::DbrOpen>> = parking_lot::Mutex::new(Vec::new());

/// Open `o` (files the system asked to open): queued for the UI, the window
/// brought to the front.
#[cfg(target_os = "macos")]
fn open_files(app: &AppHandle, o: handoff::DbrOpen) {
    match app.try_state::<DbrOpens>() {
        Some(q) => q.0.lock().push(o),
        None => return EARLY_OPENS.lock().push(o),
    }
    let _ = app.emit(DBR_OPEN_EVENT, ());
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// What `dbr` asked to open, kept until the UI takes it (`take_dbr_opens`):
/// a request that comes while the app is still starting waits for the UI.
#[derive(Default)]
pub(crate) struct DbrOpens(parking_lot::Mutex<Vec<handoff::DbrOpen>>);

struct TauriUi(AppHandle);

impl ai_api::UiBridge for TauriUi {
    fn emit(&self, channel: &str, payload: serde_json::Value) {
        let _ = self.0.emit(channel, payload);
    }
    fn open_url(&self, url: &str) -> Result<(), String> {
        use tauri_plugin_opener::OpenerExt;
        // Only web URLs; everything else is refused.
        if !(url.starts_with("https://") || url.starts_with("http://localhost") || url.starts_with("http://127.0.0.1")) {
            return Err(format!("refusing to open non-web URL: {url}"));
        }
        self.0.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
    }
}

struct TauriSink(AppHandle);

impl EventSink for TauriSink {
    fn emit(&self, event: JobEvent) {
        let _ = self.0.emit(JOB_EVENT, event);
    }
}

type R<T> = Result<T, EngineError>;

/// The running DataBrain.app when it is inside the Downloads folder (macOS):
/// launching it from there makes macOS ask for Downloads access, because the
/// app reads its own bundle. `None` elsewhere.
fn bundle_in_downloads() -> Option<std::path::PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    // …/DataBrain.app/Contents/MacOS/databrain
    let bundle = exe.parent()?.parent()?.parent()?.to_path_buf();
    if bundle.extension().is_none_or(|e| e != "app") {
        return None;
    }
    let downloads = dirs::download_dir().or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))?;
    bundle.starts_with(&downloads).then_some(bundle)
}

/// Quit requests the UI hasn't yet said it heard ([`ask_to_quit`],
/// `quit_heard`): a count of each.
#[cfg(target_os = "macos")]
pub(crate) static QUIT_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "macos")]
pub(crate) static QUIT_HEARD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How long the UI has to say it heard a quit before the app quits anyway
/// (a hung page or a dead web content process would otherwise keep it open).
#[cfg(target_os = "macos")]
const QUIT_HEARD_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Quit as closing the window does: the UI saves and asks first (`quit.ts`).
/// The window's close request reaches the UI; without a window, or when the
/// UI doesn't answer it within [`QUIT_HEARD_LIMIT`], the app ends (its
/// `RunEvent::Exit` still keeps the results and removes the spill folders).
#[cfg(target_os = "macos")]
fn ask_to_quit(app: &AppHandle) {
    use std::sync::atomic::Ordering;
    tracing::info!("quit asked: the window is asked to close");
    let Some(w) = app.get_webview_window("main") else { return app.exit(0) };
    let asked = QUIT_ASKED.fetch_add(1, Ordering::SeqCst) + 1;
    if let Err(e) = w.close() {
        tracing::warn!(error = %e, "quit: the window didn't take the close request");
        return app.exit(0);
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(QUIT_HEARD_LIMIT);
        if QUIT_HEARD.load(Ordering::SeqCst) < asked {
            tracing::warn!("quit: the window didn't answer the close request; quitting");
            app.exit(0);
        }
    });
}

/// macOS menu bar. The default Tauri menu binds ⌘W to "Close Window"; the
/// app uses ⌘W to close editor tabs, so the window item is left out. The Edit
/// menu is required for copy/paste shortcuts in text inputs on macOS. Quit
/// is DataBrain's own item: the predefined one ends the app without the
/// window being asked ([`quit_mac`]).
#[cfg(target_os = "macos")]
fn macos_menu(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem as P, Submenu};
    let app_menu = Submenu::with_items(
        app,
        "DataBrain",
        true,
        &[
            &P::about(app, None, None)?,
            &P::separator(app)?,
            &P::hide(app, None)?,
            &P::hide_others(app, None)?,
            &P::show_all(app, None)?,
            &P::separator(app)?,
            &MenuItem::with_id(app, quit_mac::QUIT_MENU_ID, "Quit DataBrain", true, Some("CmdOrCtrl+Q"))?,
        ],
    )?;
    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &P::undo(app, None)?,
            &P::redo(app, None)?,
            &P::separator(app)?,
            &P::cut(app, None)?,
            &P::copy(app, None)?,
            &P::paste(app, None)?,
            &P::select_all(app, None)?,
        ],
    )?;
    let window = Submenu::with_items(app, "Window", true, &[&P::minimize(app, None)?, &P::maximize(app, None)?, &P::fullscreen(app, None)?])?;
    Menu::with_items(app, &[&app_menu, &edit, &window])
}

pub fn run() {
    // Files given on the command line (Linux and Windows "Open With" start
    // the app with them): a DataBrain already running opens them, and this
    // one quits; else this one opens them once it is up.
    if let Some(open) = handoff::file_opens(std::env::args_os().skip(1).map(std::path::PathBuf::from)) {
        let req = handoff::OpenRequest { connection: None, items: open.items.clone(), params: Default::default(), run: false };
        match cli::runtime().map(|rt| rt.block_on(handoff::send(&background::data_dir(), &req))) {
            // None running (or the runtime couldn't start): this one opens them.
            Ok(Err(handoff::SendError::NotRunning)) | Err(_) => EARLY_OPENS.lock().push(open),
            Ok(Ok(handoff::Reply { error: None })) => return,
            // A running app was reached but refused or didn't answer (it may
            // have queued them): not a second DataBrain opening them again.
            Ok(Ok(handoff::Reply { error: Some(e) })) | Ok(Err(handoff::SendError::Failed(e))) => {
                eprintln!("DataBrain: the running DataBrain didn't open the files: {e}");
                return;
            }
        }
    }
    // Before the app finishes launching, so the click that starts it is told.
    #[cfg(target_os = "macos")]
    notify_mac::install_click_handler(open_job_run);
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        // Inactive (no key) unless the build sets plugins.updater.pubkey.
        .plugin(tauri_plugin_updater::Builder::new().target(updates::updater_target()).build())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            logging::init("databrain", Some(&dir), cfg!(debug_assertions));
            let workspace = match Workspace::open(dir.join("workspace.db")) {
                Ok(w) => Arc::new(w),
                Err(e) => {
                    // Say why before quitting (a workspace from a newer DataBrain,
                    // a failed backup…), instead of closing without a word.
                    tracing::error!(error = %e, "cannot open the workspace");
                    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.hide();
                    }
                    let handle = app.handle().clone();
                    app.dialog()
                        .message(format!("DataBrain can't open its workspace ({}):\n\n{e}", dir.join("workspace.db").display()))
                        .title("DataBrain")
                        .kind(MessageDialogKind::Error)
                        .show(move |_| handle.exit(1));
                    return Ok(());
                }
            };
            let sink = Arc::new(TauriSink(app.handle().clone()));
            let ui = Arc::new(TauriUi(app.handle().clone()));
            // Passwords/tokens: OS keychain or the local encrypted vault (Settings → Security).
            let store = Arc::new(SwitchableStore::new(api::saved_store_kind(&workspace), &dir));
            let state = AppState::new(workspace, store.clone(), sink, ui);
            state.set_credential_store(store, dir.clone());
            state.move_uri_passwords();
            state.set_snapshot_dir(dir.join("outputs"));
            api::setup_drivers(&state.engine, &state.workspace, &dir, api::OracleClientSetting::AtStart);
            api::setup_oracle_agent(&state);
            // DuckDB extensions are shipped in the bundle (no runtime download).
            let bundled = app.path().resource_dir().map(|d| d.join("duckdb-extensions")).unwrap_or_default();
            api::seed_duckdb_extensions(&bundled, &dir.join("duckdb_extensions"));
            let jobs = state.job_ctx();
            let (ws, engine) = (state.workspace.clone(), state.engine.clone());
            app.manage(state);
            app.manage(DbrOpens::default());
            #[cfg(target_os = "macos")]
            {
                let _ = APP.set(app.handle().clone());
                // The background runner's failures are notified while the
                // user may be away: ask for notifications now (once) if it
                // was turned on before DataBrain asked for them.
                if background::enabled(&ws) {
                    std::thread::spawn(notify_mac::ask_ahead);
                }
            }
            // Files asked for before this point (the double-click that started the app).
            app.state::<DbrOpens>().0.lock().append(&mut EARLY_OPENS.lock());
            // `dbr` without -i: what it opens here.
            {
                let h = app.handle().clone();
                let handle: handoff::Handler = Arc::new(move |req| {
                    let conns = h.state::<AppState>().workspace.list_connections().map_err(|e| e.to_string())?;
                    let open = handoff::resolve(&conns, req)?;
                    h.state::<DbrOpens>().0.lock().push(open);
                    let _ = h.emit(DBR_OPEN_EVENT, ());
                    if let Some(w) = h.get_webview_window("main") {
                        let _ = w.unminimize();
                        let _ = w.show();
                        let _ = w.set_focus();
                    }
                    Ok(())
                });
                tauri::async_runtime::spawn(handoff::serve(dir.clone(), handle));
            }
            // History older than the retention setting (default a month), now and daily.
            {
                tauri::async_runtime::spawn(async move {
                    loop {
                        let w = ws.clone();
                        if let Ok(Ok((_, ids))) = tokio::task::spawn_blocking(move || w.prune_history()).await {
                            api::drop_history_results(&engine, &ids);
                        }
                        // AI conversations, with their own retention setting.
                        let w = ws.clone();
                        let _ = tokio::task::spawn_blocking(move || w.prune_ai_history()).await;
                        // Job run logs: each job's latest runs, within the history retention.
                        let w = ws.clone();
                        let _ = tokio::task::spawn_blocking(move || w.prune_job_run_logs(w.history_retention_days())).await;
                        tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
                    }
                });
            }
            // Scheduled jobs run while the app is open.
            tauri::async_runtime::spawn(async move { jobs::spawn_scheduler(jobs) });
            // Running now (History): the list, sent when it changes.
            {
                let st = app.state::<AppState>();
                tauri::async_runtime::spawn(api::watch_running(st.engine.clone(), st.hub.clone(), st.ui.clone()));
            }
            // Idle sessions go back to the server (setting idle_disconnect_minutes).
            {
                let engine = app.state::<AppState>().engine.clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                        // Each connection after its own idle time when it has one.
                        engine.close_idle_with(engine.idle_disconnect());
                    }
                });
            }
            // Learn how tables join from query history (every minute).
            {
                let st = app.state::<AppState>();
                let (ws, ui) = (st.workspace.clone(), st.ui.clone());
                tauri::async_runtime::spawn(crate::ai_api::learn_loop(ws, ui));
            }
            #[cfg(target_os = "macos")]
            {
                app.set_menu(macos_menu(app.handle())?)?;
                app.on_menu_event(|app, e| {
                    if e.id() == quit_mac::QUIT_MENU_ID {
                        ask_to_quit(app);
                    }
                });
                // The Dock's Quit and logging out: asked as ⌘Q is.
                let h = app.handle().clone();
                quit_mac::install(move || ask_to_quit(&h));
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::connections::list_connectors,
            commands::connections::list_connections,
            commands::connections::save_connection,
            commands::connections::add_sample_connection,
            commands::connections::delete_connection,
            commands::connections::test_connection,
            commands::connections::cancel_test_connection,
            commands::connections::change_password,
            commands::connections::update_saved_passwords,
            commands::connections::connect,
            commands::connections::disconnect,
            commands::connections::reconnect,
            commands::connections::trust_ssh_host_key,
            commands::explorer::list_schemas,
            commands::explorer::list_objects,
            commands::explorer::list_catalogs,
            commands::explorer::list_catalog_schemas,
            commands::explorer::cached_explorer,
            commands::explorer::cached_objects,
            commands::explorer::cached_columns,
            commands::explorer::clear_explorer_cache,
            commands::explorer::refresh_schema,
            commands::explorer::revalidate_explorer,
            commands::explorer::search_objects,
            commands::explorer::complete_tables_local,
            commands::explorer::complete_tables,
            commands::explorer::complete_columns_local,
            commands::explorer::complete_routines_local,
            commands::explorer::complete_routines,
            commands::explorer::package_members,
            commands::explorer::object_ddl,
            commands::explorer::describe_object,
            commands::explorer::schema_tables,
            commands::explorer::table_layout,
            commands::queries::statement_at_cursor,
            commands::queries::statement_spans,
            commands::queries::combined_parts,
            commands::queries::kept_part_columns,
            commands::results::summarize_selection,
            commands::results::load_result,
            commands::results::edit_target,
            commands::results::result_source,
            commands::results::edit_preview,
            commands::results::apply_edits,
            commands::results::result_links,
            commands::explorer::schema_diff,
            commands::queries::explain_plan,
            commands::queries::estimate_cost,
            commands::results::related_rows_sql,
            commands::results::cancel_load,
            commands::results::dry_run_result_load,
            commands::results::check_load_target,
            commands::results::test_data_plan,
            commands::results::cached_test_data_plan,
            commands::results::generate_test_data,
            commands::results::suggest_test_data_patterns,
            commands::queries::sql_parameters,
            commands::lineage::sql_lineage,
            commands::queries::save_text_file,
            commands::queries::save_base64_file,
            commands::queries::preview_parameters,
            commands::queries::run_query,
            commands::queries::rerun_output,
            commands::queries::cancel_query,
            commands::queries::list_running_queries,
            commands::queries::stop_running_query,
            commands::queries::close_tab,
            commands::queries::set_auto_commit,
            commands::queries::read_sql_file,
            commands::connections::export_connections,
            commands::connections::import_connections_preview,
            commands::connections::import_connections,
            commands::queries::write_sql_file,
            commands::queries::sql_file_mtimes,
            commands::queries::transaction_state,
            commands::queries::end_transaction,
            commands::results::result_info,
            commands::results::fetch_page,
            commands::results::find_in_result,
            commands::results::column_stats,
            commands::results::export_result,
            commands::results::export_full_result,
            commands::system::cancel_export,
            commands::system::reveal_export_file,
            commands::results::copy_rows,
            commands::results::release_result,
            commands::library::list_saved_queries,
            commands::library::save_query,
            commands::library::delete_saved_query,
            commands::library::list_folders,
            commands::library::save_folder,
            commands::library::delete_folder,
            commands::library::list_history,
            commands::library::history_groups,
            commands::library::history_trace,
            commands::library::export_trace,
            commands::library::history_ai_trace,
            commands::library::server_details,
            commands::library::delete_history_entry,
            commands::library::delete_history_group,
            commands::library::clear_history,
            commands::library::load_tabs,
            commands::library::save_tabs,
            commands::library::get_settings,
            commands::library::set_setting,
            commands::connections::move_to_folder,
            commands::outputs::list_outputs,
            commands::outputs::results_memory,
            commands::outputs::set_results_memory,
            commands::outputs::get_output,
            commands::outputs::load_output,
            commands::outputs::rename_output,
            commands::outputs::pin_output,
            commands::outputs::keep_output,
            commands::outputs::output_diff_sql,
            commands::outputs::output_compare_pairs,
            commands::outputs::compare_outputs,
            commands::outputs::compare_load_source,
            commands::outputs::compare_suggest_keys,
            commands::outputs::results_connection,
            commands::outputs::chart_data,
            commands::library::list_notebooks,
            commands::jobs::list_jobs,
            commands::jobs::table_usage,
            commands::jobs::connection_job_steps,
            commands::jobs::rename_job_part_refs,
            commands::jobs::get_job,
            commands::jobs::save_job,
            commands::jobs::delete_job,
            commands::jobs::list_param_sets,
            commands::jobs::save_param_set,
            commands::jobs::delete_param_set,
            commands::jobs::run_job,
            commands::jobs::resume_job,
            commands::jobs::resume_job_runs,
            commands::system::reveal_logs,
            commands::system::diagnostics,
            commands::jobs::cancel_job,
            commands::jobs::notify_job_run,
            commands::jobs::take_job_run_opens,
            commands::jobs::run_moment_preview,
            commands::jobs::cancel_job_step,
            commands::jobs::dry_run_job_step,
            commands::system::load_batch_limits,
            commands::jobs::job_run_log,
            commands::jobs::job_watermark,
            commands::jobs::reset_job_watermark,
            commands::jobs::check_job_cron,
            commands::jobs::check_job_time_zone,
            commands::jobs::job_time_zones,
            commands::jobs::job_runs,
            commands::system::default_export_folder,
            commands::jobs::output_name_user,
            commands::system::reveal_job_file,
            commands::library::get_notebook,
            commands::library::save_notebook,
            commands::library::delete_notebook,
            commands::explorer::file_scan_sql,
            commands::explorer::excel_sheets,
            commands::ai::sign_in,
            commands::ai::sign_out,
            commands::ai::auth_status,
            commands::ai::cancel_sign_in,
            commands::ai::ai_list_providers,
            commands::ai::ai_save_provider,
            commands::ai::ai_delete_provider,
            commands::ai::ai_list_models,
            commands::ai::ai_provider_sign_in,
            commands::ai::ai_provider_status,
            commands::system::terminal_options,
            commands::system::dbr_command_status,
            commands::system::install_dbr_command,
            commands::system::duckdb_engine_status,
            commands::drivers::duckdb_engine_load,
            commands::ai::ai_provider_usage,
            commands::system::open_link,
            commands::system::take_dbr_opens,
            commands::system::quit_heard,
            commands::system::app_in_downloads,
            commands::system::check_for_update,
            commands::system::install_update,
            commands::jobs::background_jobs_status,
            commands::jobs::set_background_jobs,
            commands::system::move_to_applications,
            commands::ai::terminal_test,
            commands::ai::ai_provider_sign_out,
            commands::ai::ai_send,
            commands::ai::ai_ghost,
            commands::ai::ai_make_bot,
            commands::ai::ai_cancel,
            commands::ai::ai_respond,
            commands::ai::ai_sessions,
            commands::ai::ai_session_messages,
            commands::ai::ai_traces,
            commands::ai::ai_mcp_traces,
            commands::ai::ai_trace,
            commands::ai::ai_trace_steps,
            commands::ai::ai_step_history,
            commands::ai::ai_delete_session,
            commands::ai::ai_leave_session,
            commands::ai::ai_audit,
            commands::ai::mcp_config,
            commands::ai::kn_get,
            commands::ai::kn_table_notes,
            commands::ai::check_sample_sql,
            commands::explorer::explore_query,
            commands::ai::kn_objects,
            commands::ai::ai_scope,
            commands::ai::ai_put_rule,
            commands::ai::ai_delete_rule,
            commands::ai::kn_index,
            commands::ai::kn_plan,
            commands::system::credential_store,
            commands::system::set_credential_store,
            commands::drivers::oracle_client_status,
            commands::system::oracle_agent_info,
            commands::system::oracle_agent_install_file,
            commands::drivers::oracle_install_client,
            commands::system::oracle_open_download,
            commands::drivers::oracle_cancel_install,
            commands::outputs::drop_output,
            commands::outputs::drop_unpinned_outputs,
            commands::ai::kn_cancel,
            commands::ai::kn_save_note,
            commands::ai::kn_learned,
            commands::ai::session_brief,
            commands::ai::kn_set_join_status,
            commands::ai::kn_review_join,
            commands::ai::kn_join_evidence,
            commands::ai::kn_learn_now,
            commands::ai::kn_forget_learned,
            commands::ai::kn_delete_note,
            commands::ai::kn_export_notes,
            commands::ai::kn_check_target,
            commands::ai::hint_layouts,
            commands::ai::type_hints,
            commands::ai::kn_read_notes_file,
            commands::ai::kn_import_notes,
        ])
        .build(tauri::generate_context!())
        .expect("error while building DataBrain")
        .run(|app, event| {
            // macOS: a file double-clicked or opened with DataBrain.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = &event
                && let Some(open) = handoff::file_opens(urls.iter().filter_map(|u| u.to_file_path().ok()))
            {
                open_files(app, open);
            }
            if let tauri::RunEvent::Exit = event {
                // Keep each tab's last result for the next start.
                if let Some(state) = app.try_state::<AppState>() {
                    // Its queries leave the other processes' lists with it.
                    state.engine.unpublish();
                    state.engine.outputs().persist_active();
                    // Then the rows kept on disk go (unmasked copies of query results).
                    api::remove_spill_folders(&state.engine);
                }
            }
        });
}
