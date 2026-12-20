// Typed wrappers around Tauri commands. Top-level argument names are
// camelCase (Tauri converts them to the Rust snake_case parameter names);
// nested struct fields keep their serde (snake_case) names.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  RunningQuery,
  StopOutcome,
  ExploreRows,
  TableUsageView,
  Job,
  JobRun,
  JobRunEvent,
  JobLogEvent,
  RunLogEntry,
  Watermark,
  LoadDryRun,
  RunMomentPreview,
  LoadTarget,
  BatchLimits,
  ImportAction,
  NotesImportPreview,
  ExcelSheet,
  TableLayout,
  AgentEvent,
  AgentRequest,
  GhostRequest,
  BotRequest,
  AiMessageRecord,
  AiProviderRecord,
  AiSessionRecord,
  AiUiRequest,
  AuditEntry,
  AuthEvent,
  AuthStatus,
  Folder,
  FolderKind,
  KnNote,
  TableNotes,
  IndexPlan,
  CredentialStoreKind,
  OracleClientStatus,
  OracleAgentInfo,
  OracleInstallProgress,
  CredentialStoreView,
  MigrationReport,
  KnowledgeEvent,
  KnObjectPage,
  ScopeRule,
  ObjectKind,
  KnowledgeView,
  KiroStatus,
  ModelInfo,
  Notebook,
  NotebookSummary,
  ProviderView,
  ChartData,
  ChartSpec,
  OutputInfo,
  ResultsMemory,
  CompareOptions,
  ComparePair,
  CompareRun,
  CompareSpec,
  CompareSource,
  ColumnStats,
  ConnectionConfig,
  ConnectionProfile,
  ConnectionView,
  ConnectorInfo,
  ConnectorKind,
  DbObject,
  EngineError,
  ExportOptions,
  FindResult,
  HistoryEntry,
  HistoryQuery,
  JobEvent,
  ObjectDetail,
  SchemaTables,
  Page,
  ResultInfo,
  SelectionSummary,
  LoadResultArgs,
  EditTarget,
  ResultSource,
  EditStatement,
  ApplyReport,
  ResultLink,
  QueryPlan,
  SchemaDiff,
  UpdateInfo,
  BackgroundStatus,
  SqlFile,
  ImportSource,
  ImportPreview,
  ImportReport,
  LoadReport,
  ParamSet,
  RunParams,
  RunRequest,
  RunResponse,
  SavedQuery,
  SchemaInfo,
  ParamSpan,
  LineageView,
  ParamValue,
  CatalogInfo,
  CachedExplorer,
  CachedListing,
  CachedColumns,
  SchemaRefresh,
  ExplorerRevalidation,
  Span,
  TabState,
  TestResult,
  ViewSpec,
  CostEstimate,
  TestDataOutput,
  TestDataPlan,
  TestDataAi,
  TestDataSpec,
  ProviderUsage,
  HistoryClear,
  JoinStatus,
  LearnedView,
  SessionBrief,
  LearnReport,
  DuckdbEngineStatus,
  TerminalLaunch,
  TerminalOption,
  TerminalSetting,
} from "./types";
import type { CombinedStatementView } from "./bindings/CombinedStatementView";
import type { ConnectionJobStep } from "./bindings/ConnectionJobStep";
import type { RowChange } from "./gridEdits";
import type { PasswordChanged } from "./bindings/PasswordChanged";
import type { PasswordUpdate } from "./bindings/PasswordUpdate";
import type { DbrCommand } from "./bindings/DbrCommand";
import type { DbrOpen } from "./bindings/DbrOpen";
import type { JobRunRef } from "./bindings/JobRunRef";
import type { JobListing } from "./bindings/JobListing";
// Event payloads (crates/app/src/events.rs).
import type { ExportPhase } from "./bindings/ExportPhase";
import type { ExportProgressEvent } from "./bindings/ExportProgressEvent";
import type { LoadProgressEvent } from "./bindings/LoadProgressEvent";
import type { OracleAgentEvent } from "./bindings/OracleAgentEvent";
import type { UpdateProgress } from "./bindings/UpdateProgress";
import type { TypeHints } from "./bindings/TypeHints";
import type { TypedColumn } from "./bindings/TypedColumn";
import type { QueryTrace } from "./bindings/QueryTrace";
import type { AiTrace } from "./bindings/AiTrace";
import type { AiTraceStep } from "./bindings/AiTraceStep";
import type { TraceExportOf } from "./bindings/TraceExportOf";
import type { ServerDetails } from "./bindings/ServerDetails";
import type { ServerDetailsRequest } from "./bindings/ServerDetailsRequest";
export type { ExportPhase, ExportProgressEvent, LoadProgressEvent, OracleAgentEvent, UpdateProgress };

export const isTauri = (): boolean =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** Normalize any rejection into an EngineError. */
export function toError(e: unknown): EngineError {
  if (e && typeof e === "object" && "message" in e) {
    const o = e as Partial<EngineError>;
    return { kind: o.kind ?? "internal", message: String(o.message), code: o.code, position: o.position, statement: o.statement };
  }
  return { kind: "internal", message: String(e) };
}

/** An SSH server whose key is not trusted yet, from the error that refused it. */
export interface SshHostKeyPrompt {
  host: string;
  port: number;
  fingerprint: string;
}

export function sshHostKeyPrompt(err: EngineError): SshHostKeyPrompt | null {
  if (err.code !== "ssh_host_key_unknown") return null;
  const m = /server (\S+):(\d+) is not trusted yet\. Its host key fingerprint is (SHA256:[A-Za-z0-9+/=]+)/.exec(err.message);
  return m ? { host: m[1], port: Number(m[2]), fingerprint: m[3] } : null;
}

/** Any command can hit an SSH server not trusted yet: the app asks the user. */
export function announceSshHostKey(err: EngineError) {
  const p = sshHostKeyPrompt(err);
  if (p && typeof window !== "undefined") window.dispatchEvent(new CustomEvent("db:ssh-host-key", { detail: p }));
}

/** What `db:password-expired` carries: the connection, and whether a run asked (it reopens a dismissed dialog). */
export type PasswordExpired = { connectionId: string; run: boolean };

/**
 * A connection whose password expired: the app offers to change it (the
 * server refuses anything else until then). `connectionId` is the one the
 * failing call or run was on.
 */
export function announcePasswordExpired(err: EngineError, connectionId: string | null | undefined, run = false) {
  if (err.code === "password_expired" && connectionId && typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent<PasswordExpired>("db:password-expired", { detail: { connectionId, run } }));
  }
}

/**
 * Calls the user makes happen (connecting, opening the explorer): only
 * they open the dialog. Not completions as one types, revalidation or
 * prefetch, which fail quietly and would take the keyboard mid-word.
 */
const ASKED_BY_THE_USER = new Set(["connect", "list_catalogs", "list_schemas", "list_objects"]);

/** The saved connection a command is about, from its arguments. */
function connectionOf(args?: Record<string, unknown>): string | null {
  if (!args) return null;
  const req = args.req as { connection_id?: unknown } | undefined;
  for (const v of [args.id, args.connId, args.connectionId, args.connection_id, req?.connection_id]) if (typeof v === "string" && v) return v;
  return null;
}

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(cmd, args);
  } catch (e) {
    const err = toError(e);
    // Any command can hit a missing Oracle client (connect, explorer, test).
    if (err.code === "oracle_client_missing" && typeof window !== "undefined") window.dispatchEvent(new CustomEvent("db:oracle-client-missing"));
    announceSshHostKey(err);
    if (ASKED_BY_THE_USER.has(cmd)) announcePasswordExpired(err, connectionOf(args));
    throw err;
  }
}

export const api = {
  listConnectors: () => call<ConnectorInfo[]>("list_connectors"),
  listConnections: () => call<ConnectionView[]>("list_connections"),
  /** The sample "shop" database as a SQLite connection (the same one when asked again). */
  addSampleConnection: () => call<ConnectionProfile>("add_sample_connection"),
  /** `extraSecrets`: keychain slots (`ssh`, `client_secret`, `passphrase`); "" deletes. */
  saveConnection: (
    profile: ConnectionProfile,
    secret: string | null,
    clearSecret = false,
    extraSecrets: Record<string, string> = {},
  ) =>
    call<ConnectionProfile>("save_connection", {
      args: { profile, secret, clear_secret: clearSecret, extra_secrets: extraSecrets },
    }),
  deleteConnection: (id: string) => call<void>("delete_connection", { id }),
  testConnection: (
    config: ConnectionConfig,
    secret: string | null,
    connectionId: string | null,
    sshSecret: string | null = null,
    testId: string | null = null,
  ) => call<TestResult>("test_connection", { config, secret, connectionId, sshSecret, testId }),
  /** Stop a running test (the dialog's Cancel button). */
  cancelTestConnection: (testId: string) => call<boolean>("cancel_test_connection", { testId }),
  signIn: (id: string) => call<AuthStatus>("sign_in", { id }),
  signOut: (id: string) => call<void>("sign_out", { id }),
  authStatus: (id: string) => call<AuthStatus>("auth_status", { id }),
  cancelSignIn: () => call<void>("cancel_sign_in"),
  connect: (id: string) => call<string>("connect", { id }),
  disconnect: (id: string) => call<void>("disconnect", { id }),
  /** Sign in again on the next call (metadata session and idle tabs), so rights granted since the login apply. */
  reconnect: (id: string) => call<number>("reconnect", { id }),
  /** Change the connection's password on the server, then the saved one. */
  /** Change the password on the server and the saved one; the other connections signing in as the same user. */
  /** `current`: `null` uses the password saved for the connection (it never comes to the window). */
  changePassword: (id: string, current: string | null, next: string) => call<PasswordChanged>("change_password", { id, current, new: next }),
  /** Save the new password for those of them that `ids` names, each once it signs in there. */
  updateSavedPasswords: (source: string, ids: string[], next: string) => call<PasswordUpdate[]>("update_saved_passwords", { source, ids, new: next }),
  /** Pin a checked SSH host key on the saved connections through `host:port` that have none. */
  trustSshHostKey: (host: string, port: number, fingerprint: string) => call<number>("trust_ssh_host_key", { host, port, fingerprint }),

  listSchemas: (id: string) => call<SchemaInfo[]>("list_schemas", { id }),
  /** `background`: listed ahead of time (the backend's background catalog session), not for a click. */
  listObjects: (id: string, schema: string, background = false) => call<DbObject[]>("list_objects", { id, schema, background }),
  /** Catalogs of three-level engines (null for two-level ones). */
  listCatalogs: (id: string) => call<CatalogInfo[] | null>("list_catalogs", { id }),
  listCatalogSchemas: (id: string, catalog: string) => call<SchemaInfo[]>("list_catalog_schemas", { id, catalog }),
  /** Explorer cache (local, no network). */
  cachedExplorer: (id: string) => call<CachedExplorer>("cached_explorer", { id }),
  cachedObjects: (id: string, schema: string) => call<CachedListing | null>("cached_objects", { id, schema }),
  cachedColumns: (id: string, schema: string, name: string) => call<CachedColumns | null>("cached_columns", { id, schema, name }),
  clearExplorerCache: (id: string) => call<void>("clear_explorer_cache", { id }),
  /** Bring one schema up to date: only changed objects are fetched when the engine has versions. */
  /** `background`: the explorer re-checking a schema it showed from its cache; Refresh is the user's. */
  refreshSchema: (id: string, schema: string, background = false) => call<SchemaRefresh>("refresh_schema", { id, schema, background }),
  /** One fingerprint query; changed cached schemas are refreshed table by table. */
  revalidateExplorer: (id: string, open: string[], force: boolean) => call<ExplorerRevalidation>("revalidate_explorer", { id, open, force }),
  searchObjects: (id: string, query: string, limit?: number) =>
    call<DbObject[]>("search_objects", { id, query, limit: limit ?? null }),
  /** Completion: tables from the local knowledge index (no network). */
  completeTablesLocal: (id: string, schema: string | null, query: string, limit: number) =>
    call<DbObject[]>("complete_tables_local", { id, schema, query, limit }),
  /** Completion: tables filtered on the server (one schema when given). */
  completeTables: (id: string, schema: string | null, query: string, limit: number) =>
    call<DbObject[]>("complete_tables", { id, schema, query, limit }),
  /** Completion: functions/procedures/packages seen before (no network). */
  completeRoutinesLocal: (id: string, schema: string | null, query: string, limit: number) =>
    call<DbObject[]>("complete_routines_local", { id, schema, query, limit }),
  /** Completion: functions/procedures/packages filtered on the server. */
  completeRoutines: (id: string, schema: string | null, query: string, limit: number) =>
    call<DbObject[]>("complete_routines", { id, schema, query, limit }),
  /** Full DDL of a table, view or routine (null when the engine can't produce it). */
  /** `fresh`: asked of the server now (Reload); otherwise a table's DDL may come with its description of the last half minute. */
  objectDdl: (id: string, schema: string, name: string, kind: ObjectKind, fresh = false) => call<string | null>("object_ddl", { id, schema, name, kind, fresh }),
  /** Functions/procedures of an Oracle package. */
  packageMembers: (id: string, schema: string, pkg: string) => call<DbObject[]>("package_members", { id, schema, package: pkg }),
  completeColumnsLocal: (id: string, schema: string, name: string) =>
    call<string[] | null>("complete_columns_local", { id, schema, name }),
  /** `fresh`: asked of the server now (Refresh); otherwise one made in the last half minute is reused. */
  describeObject: (id: string, schema: string, name: string, fresh = false) =>
    call<ObjectDetail>("describe_object", { id, schema, name, fresh }),
  /** A schema's tables for the ER diagram: live, or the explorer cache's when the server can't be read (`offline` says why). */
  schemaTables: (id: string, schema: string) => call<SchemaTables>("schema_tables", { id, schema }),
  tableLayout: (id: string, schema: string, name: string) => call<TableLayout>("table_layout", { id, schema, name }),

  /** Column lineage of a script; `check` = describe uncached tables and EXPLAIN each query (never runs it). */
  sqlLineage: (connectionId: string | null, kind: ConnectorKind, sql: string, params: Record<string, ParamValue>, check: boolean) =>
    call<LineageView>("sql_lineage", { connectionId, kind, sql, params, check }),
  saveTextFile: (path: string, contents: string) => call<void>("save_text_file", { path, contents }),
  saveBase64File: (path: string, data: string) => call<void>("save_base64_file", { path, data }),
  /** `:name` parameters of an editor text (outside strings/comments, not `::` casts). */
  sqlParameters: (kind: ConnectorKind, text: string) => call<ParamSpan[]>("sql_parameters", { kind, text }),
  /** What each value becomes in the SQL (`'2026-09-09'`, `2000`; null = empty). */
  previewParameters: (kind: ConnectorKind, values: Record<string, ParamValue>) =>
    call<Record<string, string | null>>("preview_parameters", { kind, values }),
  statementAtCursor: (kind: ConnectorKind, text: string, cursor: number) =>
    call<Span | null>("statement_at_cursor", { kind, text, cursor }),
  statementSpans: (kind: ConnectorKind, text: string) => call<Span[]>("statement_spans", { kind, text }),
  /** The combined statements of an editor text, their parts and the parts' connections (UTF-16 offsets). */
  combinedParts: (kind: ConnectorKind, text: string) => call<CombinedStatementView[]>("combined_parts", { kind, text }),
  /** A combined query's part's columns as pushdown last read them (by connection and the part's bound SQL; never asks the server). */
  keptPartColumns: (connectionId: string, sql: string) => call<string[]>("kept_part_columns", { connectionId, sql }),
  runQuery: (req: RunRequest) => call<RunResponse>("run_query", { req }),
  /** Run the statement of output `handle` again as that result only; the tab's other results stay. */
  rerunOutput: (req: RunRequest, handle: string) => call<RunResponse>("rerun_output", { req, handle }),
  cancelQuery: (jobId: string) => call<boolean>("cancel_query", { jobId }),
  /** Every query running now on this workspace (History → Running now). */
  listRunningQueries: () => call<RunningQuery[]>("list_running_queries"),
  /** Stop a running query, wherever it runs. */
  stopRunningQuery: (id: string) => call<StopOutcome>("stop_running_query", { id }),
  closeTab: (tabId: string) => call<void>("close_tab", { tabId }),
  readSqlFile: (path: string) => call<SqlFile>("read_sql_file", { path }),
  /** Write connections (all when `ids` is null) to a file, without secrets. */
  exportConnections: (ids: string[] | null, path: string) => call<number>("export_connections", { ids, path }),
  importConnectionsPreview: (source: ImportSource, path: string | null) => call<ImportPreview>("import_connections_preview", { source, path }),
  importConnections: (source: ImportSource, path: string | null, picks: number[]) => call<ImportReport>("import_connections", { source, path, picks }),
  /** Save a file; `expectedMtime` refuses to overwrite one changed outside since. Resolves to the new mtime. */
  writeSqlFile: (path: string, text: string, expectedMtime: number | null) => call<number>("write_sql_file", { path, text, expectedMtime }),
  sqlFileMtimes: (paths: string[]) => call<(number | null)[]>("sql_file_mtimes", { paths }),
  setAutoCommit: (tabId: string, on: boolean) => call<void>("set_auto_commit", { tabId, on }),
  transactionState: (connectionId: string, sessionKey: string) => call<boolean>("transaction_state", { connectionId, sessionKey }),
  /** COMMIT (true) or ROLLBACK; resolves to whether a transaction is still open. */
  endTransaction: (connectionId: string, sessionKey: string, commit: boolean) => call<boolean>("end_transaction", { connectionId, sessionKey, commit }),

  resultInfo: (resultId: string) => call<ResultInfo>("result_info", { resultId }),
  fetchPage: (resultId: string, view: ViewSpec, offset: number, limit: number) =>
    call<Page>("fetch_page", { resultId, view, offset, limit }),
  findInResult: (resultId: string, view: ViewSpec, query: string, limit: number, columns?: number[] | null, wholeWord = false) =>
    call<FindResult>("find_in_result", { resultId, view, query, limit, columns: columns ?? null, wholeWord }),
  /** The table a result can be edited in (rejects with the reason when it can't). */
  editTarget: (resultId: string) => call<EditTarget>("edit_target", { resultId }),
  /** The one table a result's query reads (null: another kind of query). */
  resultSource: (resultId: string) => call<ResultSource | null>("result_source", { resultId }),
  editPreview: (resultId: string, target: EditTarget, changes: RowChange[]) => call<EditStatement[]>("edit_preview", { resultId, target, changes }),
  /** `confirmed`: the user agreed to save on a production connection (refused there without it). */
  applyEdits: (resultId: string, changes: RowChange[], confirmed = false) => call<ApplyReport>("apply_edits", { resultId, changes, confirmed }),
  /** Compare two schemas; the script makes `target` like `source` (not run). */
  schemaDiff: (source: { connection_id: string; schema: string }, target: { connection_id: string; schema: string }) => call<SchemaDiff>("schema_diff", { source, target }),
  /** Foreign keys from and to the table a result was read from. */
  resultLinks: (resultId: string) => call<ResultLink[]>("result_links", { resultId }),
  /** EXPLAIN one statement on the tab's session (`analyze` runs it: reads only). */
  explainPlan: (connectionId: string, sessionKey: string, sql: string, analyze: boolean, params?: Record<string, ParamValue>) =>
    call<QueryPlan>("explain_plan", { connectionId, sessionKey, sql, analyze, params: params ?? null }),
  /** What one statement would scan, without running it (BigQuery dry run, Snowflake/Databricks EXPLAIN). */
  estimateCost: (connectionId: string, sessionKey: string, sql: string, params?: Record<string, ParamValue>, auto = false) =>
    call<CostEstimate>("estimate_cost", { connectionId, sessionKey, sql, params: params ?? null, auto }),
  /** The query for the rows a link leads to (one value list per row, in `link.columns` order). */
  relatedRowsSql: (resultId: string, link: ResultLink, rows: (string | null)[][]) => call<string>("related_rows_sql", { resultId, link, rows }),
  /** Copy a result's fetched rows into a table (job load code). */
  loadResult: (resultId: string, args: LoadResultArgs, loadId: string) => call<LoadReport>("load_result", { resultId, args, loadId }),
  cancelLoad: (loadId: string) => call<boolean>("cancel_load", { loadId }),
  dryRunResultLoad: (resultId: string, args: LoadResultArgs) => call<LoadDryRun>("dry_run_result_load", { resultId, args }),
  checkLoadTarget: (connectionId: string, table: string) => call<LoadTarget>("check_load_target", { connectionId, table }),
  /** Columns of a table and what generated test data would put in each. */
  testDataPlan: (connectionId: string, schema: string, name: string) => call<TestDataPlan>("test_data_plan", { connectionId, schema, name }),
  /** The plan from the AI index or explorer cache (no database call); null when neither has the table. */
  cachedTestDataPlan: (connectionId: string, schema: string, name: string) =>
    call<TestDataPlan | null>("cached_test_data_plan", { connectionId, schema, name }),
  /** Make up rows for a table (nothing is written): an output to preview or load. */
  /** With `ai`, an AI model writes the text columns first; cancel it with `aiCancel(requestId)`. */
  generateTestData: (connectionId: string, schema: string, name: string, spec: TestDataSpec, ai: TestDataAi | null = null, requestId: string | null = null) =>
    call<TestDataOutput>("generate_test_data", { connectionId, schema, name, spec, ai, requestId }),
  /** Patterns the AI suggests for the table's columns (only those that work); cancel with `aiCancel(requestId)`. */
  suggestTestDataPatterns: (connectionId: string, schema: string, name: string, spec: TestDataSpec, ai: TestDataAi, requestId: string | null = null) =>
    call<Record<string, string>>("suggest_test_data_patterns", { connectionId, schema, name, spec, ai, requestId }),
  summarizeSelection: (resultId: string, view: ViewSpec, columns: number[], offset: number, limit: number) =>
    call<SelectionSummary>("summarize_selection", { resultId, view, columns, offset, limit }),
  columnStats: (resultId: string, view: ViewSpec, column: number) =>
    call<ColumnStats>("column_stats", { resultId, view, column }),
  /** Run the result's query again without the row limit and write every row to `path`. */
  exportFullResult: (resultId: string, options: ExportOptions, path: string, exportId: string) =>
    call<number>("export_full_result", { resultId, options, path, exportId }),
  cancelExport: (exportId: string) => call<boolean>("cancel_export", { exportId }),
  /** Show the file a finished full export wrote in Finder/Explorer. */
  revealExportFile: (exportId: string) => call<void>("reveal_export_file", { exportId }),
  exportResult: (resultId: string, view: ViewSpec, options: ExportOptions, path: string) =>
    call<number>("export_result", { resultId, view, options, path }),
  copyRows: (
    resultId: string,
    view: ViewSpec,
    offset: number,
    limit: number,
    options: ExportOptions,
  ) => call<string>("copy_rows", { resultId, view, offset, limit, options }),
  releaseResult: (resultId: string) => call<boolean>("release_result", { resultId }),

  listSavedQueries: (search: string | null) =>
    call<SavedQuery[]>("list_saved_queries", { search }),
  saveQuery: (query: SavedQuery) => call<SavedQuery>("save_query", { query }),
  deleteSavedQuery: (id: string) => call<void>("delete_saved_query", { id }),

  listFolders: (kind: FolderKind) => call<Folder[]>("list_folders", { kind }),
  saveFolder: (folder: Folder) => call<Folder>("save_folder", { folder }),
  deleteFolder: (id: string) => call<void>("delete_folder", { id }),
  moveToFolder: (kind: FolderKind, itemId: string, folderId: string | null) =>
    call<void>("move_to_folder", { kind, itemId, folderId }),

  listJobs: () => call<JobListing>("list_jobs"),
  /** The table explorer's Usage of a table: learned figures, history naming it, job steps (all local). */
  tableUsage: (connectionId: string, schema: string, name: string) => call<TableUsageView>("table_usage", { connectionId, schema, name }),
  /** Job steps that use a connection: as theirs, as a load target, or through a part (`@name`). */
  connectionJobSteps: (id: string) => call<ConnectionJobStep[]>("connection_job_steps", { id }),
  /** After a rename from `oldName`: the job steps whose parts still name it so; with `apply`, their SQL updated. */
  renameJobPartRefs: (id: string, oldName: string, apply: boolean) => call<ConnectionJobStep[]>("rename_job_part_refs", { id, oldName, apply }),
  getJob: (id: string) => call<Job>("get_job", { id }),
  saveJob: (job: Job) => call<Job>("save_job", { job }),
  deleteJob: (id: string) => call<void>("delete_job", { id }),
  /** `nodes`: run only these steps (their upstream outputs must exist). */
  runJob: (id: string, nodes?: string[], params?: RunParams) => call<JobRun>("run_job", { id, nodes: nodes ?? null, params: params ?? null }),
  listParamSets: () => call<ParamSet[]>("list_param_sets"),
  saveParamSet: (set: ParamSet) => call<ParamSet>("save_param_set", { set }),
  deleteParamSet: (id: string) => call<void>("delete_param_set", { id }),
  /** Run again the steps that did not succeed last time (or in the run `runId`, with its values), and what follows them. */
  resumeJob: (id: string, runId?: number) => call<JobRun>("resume_job", { id, runId: runId ?? null }),
  /** Resume these runs one after another (each for its own day), in this order. */
  resumeJobRuns: (id: string, runIds: number[]) => call<JobRun>("resume_job_runs", { id, runIds }),
  cancelJob: (id: string) => call<boolean>("cancel_job", { id }),
  /** A desktop notification that a run ended (sent while the window isn't focused). */
  /** `run`: the job run a click on the notification opens (macOS). */
  notifyJobRun: (title: string, body: string, failed: boolean, run: JobRunRef) => call<void>("notify_job_run", { title, body, failed, run }),
  cancelJobStep: (id: string, nodeId: string) => call<boolean>("cancel_job_step", { id, nodeId }),
  /** Check a load step of `job` (as edited) without keeping any change. */
  dryRunJobStep: (job: Job, nodeId: string) => call<LoadDryRun>("dry_run_job_step", { job, nodeId }),
  /** What `:run_date` / `:run_time` are in a step's SQL for a run for `date` (`2026-11-18`; null: now). */
  runMomentPreview: (job: Job, nodeId: string, date: string | null) => call<RunMomentPreview>("run_moment_preview", { job, nodeId, date }),
  /** INSERT batch sizes a connection type allows (load steps). */
  loadBatchLimits: (kind: string) => call<BatchLimits>("load_batch_limits", { kind }),
  /** What else uses an output name (for a step of `jobId`), or null when free. */
  outputNameUser: (name: string, jobId: string) => call<string | null>("output_name_user", { name, jobId }),
  defaultExportFolder: () => call<string | null>("default_export_folder"),
  /** Show the file a job's export step last wrote. */
  revealJobFile: (jobId: string, nodeId: string) => call<void>("reveal_job_file", { jobId, nodeId }),
  /** Show the folder of the diagnostic log files. */
  revealLogs: () => call<void>("reveal_logs"),
  /** The text of a bug report: version, system, connection types, recent warnings and errors (redacted). */
  diagnostics: () => call<string>("diagnostics"),
  /** Log of one run of a job, oldest first. */
  jobRunLog: (id: string, runId: number) => call<RunLogEntry[]>("job_run_log", { id, runId }),
  jobWatermark: (id: string, nodeId: string, column: string) => call<Watermark | null>("job_watermark", { id, nodeId, column }),
  resetJobWatermark: (id: string, nodeId: string) => call<void>("reset_job_watermark", { id, nodeId }),
  /** Why a cron expression can't be a job's schedule (what a save says), or null. */
  checkJobCron: (cron: string) => call<string | null>("check_job_cron", { cron }),
  /** Why a time zone can't be a job's, or null. */
  checkJobTimeZone: (timeZone: string) => call<string | null>("check_job_time_zone", { timeZone }),
  /** The IANA time zone names a job may use. */
  jobTimeZones: () => call<string[]>("job_time_zones"),
  jobRuns: (id: string, limit?: number) => call<JobRun[]>("job_runs", { id, limit: limit ?? null }),
  listNotebooks: () => call<NotebookSummary[]>("list_notebooks"),
  getNotebook: (id: string) => call<Notebook>("get_notebook", { id }),
  saveNotebook: (notebook: Notebook) => call<Notebook>("save_notebook", { notebook }),
  deleteNotebook: (id: string) => call<void>("delete_notebook", { id }),
  /** `preview`: `LIMIT 1000` on each statement; false reads every row (an import). */
  fileScanSql: (path: string, allSheets = false, preview = true) => call<string>("file_scan_sql", { path, allSheets, preview }),
  excelSheets: (path: string) => call<ExcelSheet[]>("excel_sheets", { path }),

  listOutputs: () => call<OutputInfo[]>("list_outputs"),
  /** The memory results may use (Settings → Queries) and how much they use now. */
  resultsMemory: () => call<ResultsMemory>("results_memory"),
  /** `mb`: a chosen size; null: automatic (a quarter of the computer's memory). */
  setResultsMemory: (mb: number | null) => call<ResultsMemory>("set_results_memory", { mb }),
  getOutput: (reference: string) => call<OutputInfo>("get_output", { reference }),
  dropOutput: (reference: string) => call<OutputInfo>("drop_output", { reference }),
  dropUnpinnedOutputs: () => call<number>("drop_unpinned_outputs"),
  loadOutput: (reference: string) => call<OutputInfo>("load_output", { reference }),
  renameOutput: (handle: string, name: string | null) => call<OutputInfo>("rename_output", { handle, name }),
  pinOutput: (handle: string, pinned: boolean) => call<OutputInfo>("pin_output", { handle, pinned }),
  keepOutput: (handle: string, kept: boolean) => call<OutputInfo>("keep_output", { handle, kept }),
  /** `exact`: `mapping` is every pair to compare (no automatic matching). */
  outputDiffSql: (before: string, after: string, keys: string[], mapping: [string, string][] = [], exact = false, options: CompareOptions | null = null) =>
    call<string>("output_diff_sql", { before, after, keys, mapping, exact, options }),
  /** Compare two outputs: exact counts and the differing rows (a result to page). */
  compareOutputs: (spec: CompareSpec, tabId: string) => call<CompareRun>("compare_outputs", { spec, tabId }),
  /** The output a compare side stands for (a table or file is read now). */
  compareLoadSource: (source: CompareSource, tabId: string, side: "before" | "after") => call<OutputInfo>("compare_load_source", { source, tabId, side }),
  /** Key columns unique and not NULL on both sides (empty when none). */
  compareSuggestKeys: (before: string, after: string, mapping: [string, string][], exact = true) =>
    call<string[]>("compare_suggest_keys", { before, after, mapping, exact }),
  /** The pairs a compare would use, with their types and how each compares. */
  outputComparePairs: (before: string, after: string, mapping: [string, string][], exact = true, options: CompareOptions | null = null) =>
    call<ComparePair[]>("output_compare_pairs", { before, after, mapping, exact, options }),
  resultsConnection: () => call<string>("results_connection"),
  chartData: (resultId: string, view: ViewSpec, spec: ChartSpec) => call<ChartData>("chart_data", { resultId, view, spec }),

  aiListProviders: () => call<ProviderView[]>("ai_list_providers"),
  aiSaveProvider: (record: AiProviderRecord, apiKey?: string | null) =>
    call<AiProviderRecord>("ai_save_provider", { args: { record, api_key: apiKey ?? null } }),
  aiDeleteProvider: (id: string) => call<void>("ai_delete_provider", { id }),
  aiListModels: (id: string) => call<ModelInfo[]>("ai_list_models", { id }),
  aiProviderSignIn: (id: string) => call<void>("ai_provider_sign_in", { id }),
  aiProviderSignOut: (id: string) => call<void>("ai_provider_sign_out", { id }),
  aiProviderStatus: (id: string) => call<KiroStatus>("ai_provider_status", { id }),
  aiProviderUsage: (id: string, sinceDay: number, sinceMonth: number) =>
    call<ProviderUsage>("ai_provider_usage", { id, sinceDay, sinceMonth }),
  duckdbEngineStatus: () => call<DuckdbEngineStatus>("duckdb_engine_status"),
  duckdbEngineLoad: (path: string | null) => call<DuckdbEngineStatus>("duckdb_engine_load", { path }),
  openLink: (url: string) => call<void>("open_link", { url }),
  /** The latest DataBrain release compared with this app (null: none found). */
  checkForUpdate: () => call<UpdateInfo | null>("check_for_update"),
  /** Download, verify and install the update, then restart (progress: `onUpdateEvent`). */
  installUpdate: () => call<void>("install_update"),
  backgroundJobsStatus: () => call<BackgroundStatus>("background_jobs_status"),
  /** Run scheduled jobs also when the app is closed (installs or removes the OS entry). */
  setBackgroundJobs: (on: boolean) => call<BackgroundStatus>("set_background_jobs", { on }),
  terminalOptions: () => call<TerminalOption[]>("terminal_options"),
  /** Where the `dbr` command stands (on the PATH or not). */
  dbrCommandStatus: () => call<DbrCommand>("dbr_command_status"),
  /** Put `dbr` on the PATH; where it stands then. */
  installDbrCommand: () => call<DbrCommand>("install_dbr_command"),
  appInDownloads: () => call<string | null>("app_in_downloads"),
  moveToApplications: (replace: boolean) => call<void>("move_to_applications", { replace }),
  terminalTest: (setting: TerminalSetting) => call<TerminalLaunch>("terminal_test", { setting }),
  aiSend: (args: AgentRequest) => call<string>("ai_send", { args }),
  aiCancel: (runId: string) => call<boolean>("ai_cancel", { runId }),
  /** Inline completion at the cursor; cancel with `aiCancel(requestId)`. */
  aiGhost: (requestId: string, request: GhostRequest) => call<string>("ai_ghost", { requestId, request }),
  /** A bot pack the AI writes from a description (its JSON, not checked yet); cancel with `aiCancel(requestId)`. */
  aiMakeBot: (requestId: string, request: BotRequest) => call<string>("ai_make_bot", { requestId, request }),
  aiRespond: (requestId: string, response: unknown) => call<boolean>("ai_respond", { requestId, response }),
  aiSessions: (connectionId: string | null) => call<AiSessionRecord[]>("ai_sessions", { connectionId }),
  aiSessionMessages: (sessionId: string) => call<AiMessageRecord[]>("ai_session_messages", { sessionId }),
  aiTraces: (sessionId: string) => call<AiTrace[]>("ai_traces", { sessionId }),
  aiMcpTraces: () => call<AiTrace[]>("ai_mcp_traces"),
  aiTrace: (traceId: string) => call<AiTrace | null>("ai_trace", { traceId }),
  aiTraceSteps: (traceId: string, beforeSeq?: number) => call<AiTraceStep[]>("ai_trace_steps", { traceId, beforeSeq: beforeSeq ?? null }),
  aiStepHistory: (stepId: number) => call<HistoryEntry[]>("ai_step_history", { stepId }),
  aiDeleteSession: (id: string) => call<void>("ai_delete_session", { id }),
  /** A chat closed in the panel (kept in history): its outputs may be freed for memory. */
  aiLeaveSession: (id: string) => call<void>("ai_leave_session", { id }),
  aiAudit: () => call<AuditEntry[]>("ai_audit"),
  mcpConfig: () => call<unknown>("mcp_config"),

  knGet: (connectionId: string) => call<KnowledgeView>("kn_get", { connectionId }),
  /** The notes about one table or its columns (approved and proposed). */
  knTableNotes: (connectionId: string, schema: string, name: string) => call<TableNotes>("kn_table_notes", { connectionId, schema, name }),
  /** The table explorer's sample SQL is one read without parameters (else why not). */
  checkSampleSql: (connectionId: string, sql: string) => call<void>("check_sample_sql", { connectionId, sql }),
  /** One table explorer read (profile, statistics, top values, count) on session `key`: one read or refused. */
  exploreQuery: (connectionId: string, key: string, sql: string) => call<ExploreRows>("explore_query", { connectionId, key, sql }),
  /** Tables the AI may use matching `filter` (schema.name or comment), one page at a time. */
  knObjects: (connectionId: string, filter: string, offset: number, limit: number) =>
    call<KnObjectPage>("kn_objects", { connectionId, filter, offset, limit }),
  /** The AI scope: which schemas and tables the AI may use on a connection. */
  aiScope: (connectionId: string) => call<ScopeRule[]>("ai_scope", { connectionId }),
  aiPutRule: (connectionId: string, rule: ScopeRule) => call<void>("ai_put_rule", { connectionId, rule }),
  aiDeleteRule: (connectionId: string, schema: string, table: string) => call<void>("ai_delete_rule", { connectionId, schema, table }),
  oracleClientStatus: (libDir?: string | null) => call<OracleClientStatus>("oracle_client_status", { libDir: libDir || null }),
  oracleAgentInfo: () => call<OracleAgentInfo>("oracle_agent_info"),
  oracleAgentInstallFile: (path: string) => call<OracleAgentInfo>("oracle_agent_install_file", { path }),
  oracleInstallClient: () => call<OracleClientStatus>("oracle_install_client"),
  oracleOpenDownload: () => call<void>("oracle_open_download"),
  oracleCancelInstall: () => call<void>("oracle_cancel_install"),
  credentialStore: () => call<CredentialStoreView>("credential_store"),
  setCredentialStore: (kind: CredentialStoreKind) => call<MigrationReport>("set_credential_store", { kind }),
  knPlan: (connectionId: string) => call<IndexPlan>("kn_plan", { connectionId }),
  knCancel: (connectionId: string) => call<boolean>("kn_cancel", { connectionId }),
  /** Index in the background; unchanged schemas are skipped unless `full`. */
  knIndex: (connectionId: string, scope?: string[] | null, batch?: number | null, full = false) =>
    call<void>("kn_index", { connectionId, scope: scope ?? null, batch: batch ?? null, full }),
  knSaveNote: (note: KnNote) => call<KnNote>("kn_save_note", { note }),
  knDeleteNote: (id: string) => call<void>("kn_delete_note", { id }),
  knLearned: (connectionId: string) => call<LearnedView>("kn_learned", { connectionId }),
  /** The session bot's brief of the tab in front: its tables, recent and most used ones, the last failed run (local data only). */
  sessionBrief: (connectionId: string, sql: string) => call<SessionBrief>("session_brief", { connectionId, sql }),
  knSetJoinStatus: (id: number, status: JoinStatus) => call<void>("kn_set_join_status", { id, status }),
  knReviewJoin: (id: number, approve: boolean) => call<void>("kn_review_join", { id, approve }),
  knJoinEvidence: (joinId: number) => call<HistoryEntry[]>("kn_join_evidence", { joinId }),
  knLearnNow: (connectionId: string) => call<LearnReport>("kn_learn_now", { connectionId }),
  knForgetLearned: (connectionId: string) => call<void>("kn_forget_learned", { connectionId }),
  hintLayouts: (connectionId: string, tables: string[]) =>
    call<{ written: string; schema?: string | null; name?: string | null; layout?: TableLayout | null; error?: string | null }[]>("hint_layouts", { connectionId, tables }),
  /** Column-type hints for a slow statement: slow types it selects (Oracle), filters that convert the column (Oracle, MySQL, SQL Server). `written` as in the editor, `bound` as run. */
  typeHints: (connectionId: string, written: string, bound: string | null, result: TypedColumn[]) =>
    call<TypeHints>("type_hints", { connectionId, written, bound, result }),
  knCheckTarget: (connectionId: string, target: string) =>
    call<{ ok: boolean; target?: string | null; error?: string | null }>("kn_check_target", { connectionId, target }),
  knExportNotes: (connectionId: string, path: string) => call<number>("kn_export_notes", { connectionId, path }),
  knReadNotesFile: (connectionId: string, path: string) => call<NotesImportPreview>("kn_read_notes_file", { connectionId, path }),
  knImportNotes: (connectionId: string, actions: ImportAction[]) => call<number>("kn_import_notes", { connectionId, actions }),

  listHistory: (query: HistoryQuery) => call<HistoryEntry[]>("list_history", { query }),
  historyGroups: (groupIds: string[]) => call<HistoryEntry[]>("history_groups", { groupIds }),
  historyTrace: (id: number) => call<QueryTrace | null>("history_trace", { id }),
  /** The assistant's turn or MCP client trace that ran History entry `id` (null for the user's own). */
  historyAiTrace: (id: number) => call<AiTrace | null>("history_ai_trace", { id }),
  /** What the server recorded about a finished run (the trace's "Server details"; the app's alone). */
  serverDetails: (connectionId: string, request: ServerDetailsRequest) => call<ServerDetails>("server_details", { connectionId, request }),
  /** "Export trace…" to `path` (JSON); SQL and error text only with `includeText` (redacted). */
  exportTrace: (of: TraceExportOf, includeText: boolean, path: string) => call<void>("export_trace", { of, includeText, path }),
  /** Deletes the entries and the results they produced (not pinned or on-screen ones). Returns how many went. */
  deleteHistoryEntry: (id: number) => call<void>("delete_history_entry", { id }),
  deleteHistoryGroup: (groupId: string) => call<void>("delete_history_group", { groupId }),
  clearHistory: (what: HistoryClear, forgetLearned = false) => call<number>("clear_history", { what, forgetLearned }),

  loadTabs: () => call<TabState[]>("load_tabs"),
  saveTabs: (tabs: TabState[]) => call<void>("save_tabs", { tabs }),

  getSettings: () => call<Record<string, unknown>>("get_settings"),
  setSetting: (key: string, value: unknown) => call<void>("set_setting", { key, value }),
  /** What `dbr` asked to open since the last call (each handed once). */
  takeDbrOpens: () => call<DbrOpen[]>("take_dbr_opens"),
  /** The window's close request was heard: a quit from the menu or the Dock waits for the guard (macOS). */
  quitHeard: () => call<void>("quit_heard"),
  /** Job runs whose notification was clicked, since the last call. */
  takeJobRunOpens: () => call<JobRunRef[]>("take_job_run_opens"),
};

export function onJobEvent(handler: (e: JobEvent) => void): Promise<UnlistenFn> {
  return listen<JobEvent>("job-event", (e) => handler(e.payload));
}

/** The list of running queries, whenever it changes. */
export function onRunningQueries(handler: (list: RunningQuery[]) => void): Promise<UnlistenFn> {
  return listen<RunningQuery[]>("running-queries", (e) => handler(e.payload));
}

export function onJobRun(handler: (e: JobRunEvent) => void): Promise<UnlistenFn> {
  return listen<JobRunEvent>("job-run", (e) => handler(e.payload));
}

export function onJobRunLog(handler: (e: JobLogEvent) => void): Promise<UnlistenFn> {
  return listen<JobLogEvent>("job-run-log", (e) => handler(e.payload));
}

type AiChannelPayload = AgentEvent | AiUiRequest;

export function onAiEvent(handler: (e: AiChannelPayload) => void): Promise<UnlistenFn> {
  return listen<AiChannelPayload>("ai-event", (e) => handler(e.payload));
}

export function onAuthEvent(handler: (e: AuthEvent) => void): Promise<UnlistenFn> {
  return listen<AuthEvent>("auth-event", (e) => handler(e.payload));
}

/** First-use download of the thin Oracle driver. */
export function onOracleAgent(handler: (e: OracleAgentEvent) => void): Promise<UnlistenFn> {
  return listen<OracleAgentEvent>("oracle-agent", (e) => handler(e.payload));
}

/** Progress of a full export (query run again straight to a file). */
export function onExportProgress(handler: (e: ExportProgressEvent) => void): Promise<UnlistenFn> {
  return listen<ExportProgressEvent>("export-progress", (e) => handler(e.payload));
}

/** Progress of a "Load into…" from the grid. */
export function onLoadProgress(handler: (e: LoadProgressEvent) => void): Promise<UnlistenFn> {
  return listen<LoadProgressEvent>("load-progress", (e) => handler(e.payload));
}

export function onOracleInstall(handler: (e: OracleInstallProgress) => void): Promise<UnlistenFn> {
  return listen<OracleInstallProgress>("oracle-install", (e) => handler(e.payload));
}

/** Update install progress: bytes so far (`total` when known), then `finished`. */
export function onUpdateEvent(handler: (e: UpdateProgress) => void): Promise<UnlistenFn> {
  return listen<UpdateProgress>("update-event", (e) => handler(e.payload));
}

export function onKnowledgeEvent(handler: (e: KnowledgeEvent) => void): Promise<UnlistenFn> {
  return listen<KnowledgeEvent>("knowledge-event", (e) => handler(e.payload));
}

/** A job run's notification was clicked: take it with `api.takeJobRunOpens`. */
export function onJobRunOpen(handler: () => void): Promise<UnlistenFn> {
  return listen("job-run-open", () => handler());
}

/** `dbr` handed something to open: take it with `api.takeDbrOpens`. */
export function onDbrOpen(handler: () => void): Promise<UnlistenFn> {
  return listen("dbr-open", () => handler());
}
